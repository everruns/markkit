//! Spreadsheets (XLSX/XLSM, XLSB, XLS, ODS) → IR.
//!
//! Decisions:
//! - Own readers for every container, no third-party spreadsheet crate
//!   (calamine was dropped: its XLS/XLSB/ODS readers panicked and allocated
//!   from declared sizes, RUSTSEC-2026-0436 / RUSTSEC-2026-0628, and its dense
//!   grids had to be pre-scanned). Each reader streams cached cell values into
//!   a [`SheetSink`]; no reader allocates a grid from declared dimensions.
//! - The concrete reader is chosen by sniffing the container, not the caller's
//!   hint: `.xls` mislabelled XLSX (and vice versa) is common on the web.
//! - Cells land in a sparse, capped [`Grid`] (first `max_sheet_rows` rows,
//!   `max_sheet_cols` columns). Every cell a workbook yields, summed over
//!   sheets and including ODS repeat expansion, counts toward
//!   `max_spreadsheet_cells`.
//! - ZIP parts are read on demand through [`ZipGuard`] (bounded decompression
//!   per entry and in total). Unreferenced entries are never decompressed.
//! - Only cell values are read. Formulas are never evaluated or decoded; VBA
//!   projects / XLM macro sheets are never executed or rendered;
//!   dialog/macro/chart sheets are skipped.
//! - Hidden sheets are skipped by default (content invisible to a human reviewer
//!   is a prompt-injection vector); opt in with `include_hidden_sheets`.
//! - A sheet that fails to parse is reported as a `sheet_error` warning and the
//!   rest of the workbook still renders; resource limits abort the workbook.

use std::collections::BTreeMap;

use crate::archive::{ArchiveError, ZipGuard};
use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::format::Format;
use crate::ir::{Document, Node, Source, TableCell};
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::ole::clean_title;

mod ods;
mod value;
mod xls;
mod xlsb;
mod xlsx;
mod xmlstream;

use value::{Value, fmt_value};

pub(crate) struct SheetOutput {
    pub doc: Document,
    pub format: Format,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub sheets: usize,
    pub rows: usize,
}

fn err(msg: impl std::fmt::Display) -> Error {
    Error::SpreadsheetExtract(msg.to_string())
}

fn archive_err(e: ArchiveError) -> Error {
    match e {
        ArchiveError::Limit(m) => Error::ResourceLimit(m),
        ArchiveError::Invalid(m) => Error::SpreadsheetExtract(m),
    }
}

const OLE2_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";

/// Receives sheets and their cells from a reader, in workbook order.
pub(crate) trait SheetSink {
    /// A sheet starts; `false` skips it (its cells are not read).
    fn begin(&mut self, name: &str, visible: bool) -> bool;
    /// A non-empty cached value. Fails when `max_spreadsheet_cells` is exceeded.
    fn cell(&mut self, row: u32, col: u32, value: Value) -> Result<(), Error>;
    /// The current sheet ended.
    fn end(&mut self);
    /// The current sheet could not be read (malformed part); it is dropped.
    fn fail(&mut self, name: &str, e: Error);
    /// The workbook uses the 1904 date system (XLS reports it after opening).
    fn set_1904(&mut self, _is_1904: bool) {}
}

/// [`SheetSink`] that renders into a [`Collector`].
struct Sink<'a, 'c> {
    out: &'a mut Collector<'c>,
    is_1904: bool,
    current: Option<(String, Grid)>,
    cells: u64,
    max_cells: u64,
}

impl<'a, 'c> Sink<'a, 'c> {
    fn new(out: &'a mut Collector<'c>, is_1904: bool) -> Self {
        let max_cells = out.config.limits.max_spreadsheet_cells;
        Self {
            out,
            is_1904,
            current: None,
            cells: 0,
            max_cells,
        }
    }
}

impl SheetSink for Sink<'_, '_> {
    fn begin(&mut self, name: &str, visible: bool) -> bool {
        if !self.out.wants(name, visible) {
            return false;
        }
        self.current = Some((name.to_string(), Grid::new(self.out.config)));
        true
    }

    fn cell(&mut self, row: u32, col: u32, value: Value) -> Result<(), Error> {
        self.cells += 1;
        if self.cells > self.max_cells {
            return Err(LimitExceeded::new(
                LimitKind::MaxSpreadsheetCells,
                format!(
                    "workbook has more than {} cells (max_spreadsheet_cells)",
                    self.max_cells
                ),
            )
            .into());
        }
        if let Some((_, grid)) = self.current.as_mut() {
            grid.add(row, col, fmt_value(&value, self.is_1904));
        }
        Ok(())
    }

    fn end(&mut self) {
        if let Some((name, grid)) = self.current.take() {
            self.out.push_sheet(&name, grid);
        }
    }

    fn set_1904(&mut self, is_1904: bool) {
        self.is_1904 = is_1904;
    }

    fn fail(&mut self, name: &str, e: Error) {
        self.current = None;
        self.out
            .warn(WarningCode::SheetError, format!("sheet '{name}': {e}"));
    }
}

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<SheetOutput, Error> {
    let depth = config.limits.nesting_depth();
    let mut out = Collector::new(config);
    if bytes.starts_with(b"PK") {
        let mut zip = ZipGuard::open(bytes, config).map_err(archive_err)?;
        let has =
            |zip: &ZipGuard<'_>, name: &str| zip.names().any(|n| n.eq_ignore_ascii_case(name));
        if let Some(part) = xlsx::workbook_part(&mut zip, depth, budget)? {
            let title = read_dc_title(&mut zip, "docProps/core.xml", config, budget)?;
            let wb = xlsx::open(&mut zip, &part, depth, budget)?;
            budget.check_time()?;
            let mut sink = Sink::new(&mut out, wb.is_1904);
            for sheet in &wb.sheets {
                let Some(path) = sheet.part.as_deref() else {
                    continue;
                };
                if !sink.begin(&sheet.name, sheet.visible) {
                    continue;
                }
                let Some(data) = zip.read(path).map_err(archive_err)? else {
                    sink.fail(&sheet.name, err(format!("missing part {path}")));
                    continue;
                };
                match wb.read_sheet(&data, budget, &mut |r, c, v| sink.cell(r, c, v)) {
                    Ok(()) => sink.end(),
                    Err(e @ Error::ResourceLimit(_)) => return Err(e),
                    Err(e) => sink.fail(&sheet.name, e),
                }
            }
            return out.finish(Format::Xlsx, title);
        }
        if has(&zip, "xl/workbook.bin") {
            let title = read_dc_title(&mut zip, "docProps/core.xml", config, budget)?;
            return parse_xlsb(&mut zip, &mut out, budget, title);
        }
        if has(&zip, "mimetype") || has(&zip, "content.xml") {
            let content = zip
                .read("content.xml")
                .map_err(archive_err)?
                .ok_or_else(|| err("ODS is missing content.xml"))?;
            let title = read_dc_title(&mut zip, "meta.xml", config, budget)?;
            ods::read(&content, budget, &mut Sink::new(&mut out, false))?;
            return out.finish(Format::Ods, title);
        }
        return Err(err("ZIP container is not an XLSX, XLSB or ODS workbook"));
    }
    if bytes.starts_with(OLE2_MAGIC) {
        let comp = crate::ole::CompoundFile::open(bytes)
            .map_err(|e| err(format!("invalid XLS container: {e}")))?;
        let stream = workbook_stream(&comp, config)?;
        let title = crate::ole::title(&comp);
        budget.check_time()?;
        xls::read(&stream, budget, &mut Sink::new(&mut out, false))?;
        return out.finish(Format::Xls, title);
    }
    Err(err("not a spreadsheet (expected XLSX, XLSB, XLS or ODS)"))
}

/// The `Workbook` (BIFF8) or `Book` (BIFF5) stream, size-capped.
fn workbook_stream(
    comp: &crate::ole::CompoundFile<'_>,
    config: &MarkkitBuilder,
) -> Result<Vec<u8>, Error> {
    use crate::ole::CfbError;
    let name = ["/Workbook", "/Book"]
        .into_iter()
        .find(|n| comp.is_stream(n))
        .ok_or_else(|| err("XLS has no Workbook stream"))?;
    let cap = config.limits.max_archive_entry_size;
    match comp.read_stream(name, cap) {
        Ok(Some(stream)) => Ok(stream),
        Ok(None) => Err(err("XLS has no Workbook stream")),
        Err(CfbError::TooLarge { .. }) => Err(LimitExceeded::new(
            LimitKind::MaxArchiveEntrySize,
            format!("XLS Workbook stream exceeds {cap} bytes"),
        )
        .into()),
        Err(CfbError::Invalid(what)) => Err(err(format!("cannot read Workbook stream: {what}"))),
    }
}

fn parse_xlsb(
    zip: &mut ZipGuard<'_>,
    out: &mut Collector<'_>,
    budget: &Budget,
    title: Option<String>,
) -> Result<SheetOutput, Error> {
    let wb = xlsb::open(zip, out.config.limits.nesting_depth(), budget)?;
    budget.check_time()?;
    let mut sink = Sink::new(out, wb.is_1904);
    for sheet in &wb.sheets {
        // Chart / dialog / macro sheets and dangling relationships have no
        // worksheet part and are skipped like other non-worksheets.
        let Some(part) = sheet.part.as_deref() else {
            continue;
        };
        if !sink.begin(&sheet.name, sheet.visibility == xlsb::Visibility::Visible) {
            continue;
        }
        let Some(data) = zip.read(part).map_err(archive_err)? else {
            sink.fail(&sheet.name, err(format!("missing part {part}")));
            continue;
        };
        let res = (|| {
            for cell in wb.cells(&data) {
                if budget.expired() {
                    return Err(budget.timeout_error());
                }
                let (r, c, v) = cell?;
                sink.cell(r, c, v)?;
            }
            Ok::<_, Error>(())
        })();
        match res {
            Ok(()) => sink.end(),
            Err(e @ Error::ResourceLimit(_)) => return Err(e),
            Err(e) => sink.fail(&sheet.name, e),
        }
    }
    out.finish(Format::Xlsb, title)
}

/// Trim in place, keeping the allocation.
fn trim_owned(mut s: String) -> String {
    s.truncate(s.trim_end().len());
    let lead = s.len() - s.trim_start().len();
    s.drain(..lead);
    s
}

// ─── Grid collection (bounded) ──────────────────────────────────────

struct SheetTable {
    /// A1 range of the rendered block (bounding box of kept rows/columns).
    range: String,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    truncated_rows: bool,
    truncated_cols: bool,
}

/// Column letters for a 0-based column index (`0` -> `A`, `26` -> `AA`).
fn col_name(mut col: u32) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).expect("ASCII")
}

/// Sparse, capped cell store: keeps the first `max_rows + 1` non-empty rows
/// (header + data) and at most `max_cols` cells per row.
struct Grid {
    rows: BTreeMap<u32, BTreeMap<u32, String>>,
    max_rows: usize,
    max_cols: usize,
    truncated_rows: bool,
    truncated_cols: bool,
}

impl Grid {
    fn new(config: &MarkkitBuilder) -> Self {
        Self {
            rows: BTreeMap::new(),
            max_rows: config.limits.max_sheet_rows,
            max_cols: config.limits.max_sheet_cols.max(1),
            truncated_rows: false,
            truncated_cols: false,
        }
    }

    fn add(&mut self, r: u32, c: u32, value: String) {
        let value = trim_owned(value);
        if value.is_empty() {
            return;
        }
        let keep = self.max_rows.saturating_add(1);
        if !self.rows.contains_key(&r) && self.rows.len() >= keep {
            self.truncated_rows = true;
            match self.rows.keys().next_back() {
                Some(&last) if r < last => {
                    self.rows.pop_last();
                }
                _ => return,
            }
        }
        let row = self.rows.entry(r).or_default();
        row.insert(c, value);
        if row.len() > self.max_cols {
            row.pop_last();
            self.truncated_cols = true;
        }
    }

    /// Header + data rows, trimmed to the used column span (capped).
    fn into_table(mut self) -> Option<SheetTable> {
        let min_col = self
            .rows
            .values()
            .filter_map(|r| r.keys().next())
            .min()
            .copied()?;
        let max_col = self
            .rows
            .values()
            .filter_map(|r| r.keys().next_back())
            .max()
            .copied()?;
        let span = (max_col - min_col) as usize + 1;
        let width = if span > self.max_cols {
            self.truncated_cols = true;
            self.max_cols
        } else {
            span
        };
        let first_row = *self.rows.keys().next()?;
        let last_row = *self.rows.keys().next_back()?;
        let range = format!(
            "{}{}:{}{}",
            col_name(min_col),
            first_row as u64 + 1,
            col_name(min_col + (width as u32 - 1)),
            last_row as u64 + 1
        );
        let mut rows = self.rows.into_values().map(|cells| {
            let mut row = vec![String::new(); width];
            for (c, v) in cells {
                let idx = (c - min_col) as usize;
                if idx < width {
                    row[idx] = v;
                }
            }
            row
        });
        let first = rows.next()?;
        let rest: Vec<Vec<String>> = rows.collect();
        // GFM tables need a header row. A sheet with a single row is data, not a
        // header: label its columns A, B, … so the row renders as a data row.
        let (header, rows) = if rest.is_empty() {
            let letters = (min_col..min_col + width as u32).map(col_name).collect();
            (letters, vec![first])
        } else {
            (first, rest)
        };
        Some(SheetTable {
            range,
            header,
            rows,
            truncated_rows: self.truncated_rows,
            truncated_cols: self.truncated_cols,
        })
    }
}

struct Collector<'c> {
    config: &'c MarkkitBuilder,
    nodes: Vec<Node>,
    warnings: Vec<Warning>,
    sheets: usize,
    rows: usize,
}

impl<'c> Collector<'c> {
    fn new(config: &'c MarkkitBuilder) -> Self {
        Self {
            config,
            nodes: Vec::new(),
            warnings: Vec::new(),
            sheets: 0,
            rows: 0,
        }
    }

    fn warn(&mut self, code: WarningCode, detail: String) {
        self.warnings.push(Warning::new(code, detail));
    }

    /// Whether to render a worksheet; warns when a hidden one is skipped.
    fn wants(&mut self, name: &str, visible: bool) -> bool {
        if !visible && !self.config.include_hidden_sheets {
            self.warn(
                WarningCode::HiddenSheetSkipped,
                format!("sheet '{name}' is hidden"),
            );
            return false;
        }
        true
    }

    fn push_sheet(&mut self, name: &str, grid: Grid) {
        let (max_rows, max_cols) = (grid.max_rows, grid.max_cols);
        let Some(SheetTable {
            range,
            header,
            rows,
            truncated_rows: trunc_rows,
            truncated_cols: trunc_cols,
        }) = grid.into_table()
        else {
            return;
        };
        if trunc_rows {
            self.warn(
                WarningCode::TruncatedSheet,
                format!("sheet '{name}' truncated to {max_rows} rows"),
            );
        }
        if trunc_cols {
            self.warn(
                WarningCode::TruncatedSheet,
                format!("sheet '{name}' truncated to {max_cols} columns"),
            );
        }
        self.sheets += 1;
        self.rows += rows.len();
        let cell = |s: String| {
            TableCell::new(if s.is_empty() {
                vec![]
            } else {
                vec![Node::Text(s)]
            })
        };
        let track = self.config.track_sources;
        let src = |range: Option<String>| track.then(|| Box::new(Source::sheet(name, range)));
        self.nodes.push(Node::Heading {
            level: 2,
            children: vec![Node::Text(name.replace(['\r', '\n'], " "))],
            source: src(None),
        });
        self.nodes.push(Node::Table {
            alignments: Vec::new(),
            headers: header.into_iter().map(cell).collect(),
            rows: rows
                .into_iter()
                .map(|r| r.into_iter().map(cell).collect())
                .collect(),
            source: src(Some(range)),
        });
    }

    fn finish(&mut self, format: Format, title: Option<String>) -> Result<SheetOutput, Error> {
        Ok(SheetOutput {
            doc: Document::new(std::mem::take(&mut self.nodes)),
            format,
            title,
            warnings: std::mem::take(&mut self.warnings),
            sheets: self.sheets,
            rows: self.rows,
        })
    }
}

// ─── Document title ─────────────────────────────────────────────────

fn read_dc_title(
    zip: &mut ZipGuard<'_>,
    part: &str,
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<Option<String>, Error> {
    let Some(xml) = zip.read(part).map_err(archive_err)? else {
        return Ok(None);
    };
    Ok(dc_title(&xml, config.limits.nesting_depth(), budget))
}

fn dc_title(xml: &[u8], max_depth: usize, budget: &Budget) -> Option<String> {
    let mut title = None;
    let mut p = crate::xml::Pull::new(xml, max_depth, budget);
    crate::xml::find_first(&mut p, "title", &mut |p, _| {
        title = Some(p.text()?.into_owned());
        Ok(())
    })
    .ok()?;
    clean_title(&title?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ole::{MAX_TITLE_CHARS, summary_title};

    #[test]
    fn trim_owned_trims_unicode_whitespace() {
        assert_eq!(trim_owned("\u{a0} a b \t\n".into()), "a b");
        assert_eq!(trim_owned(" \u{3000} ".into()), "");
        assert_eq!(trim_owned("x".into()), "x");
    }

    #[test]
    fn grid_keeps_first_rows() {
        let cfg = MarkkitBuilder::default().max_sheet_rows(1);
        let mut g = Grid::new(&cfg);
        g.add(5, 0, "c".into());
        g.add(3, 0, "b".into());
        g.add(1, 0, "a".into());
        let t = g.into_table().unwrap();
        assert_eq!(t.header, vec!["a"]);
        assert_eq!(t.rows, vec![vec!["b".to_string()]]);
        assert!(t.truncated_rows);
    }

    #[test]
    fn column_names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(16_383), "XFD");
        assert_eq!(col_name(701), "ZZ");
        assert_eq!(col_name(702), "AAA");
        assert!(!col_name(u32::MAX).is_empty());
    }

    #[test]
    fn single_row_becomes_data_under_column_letters() {
        let cfg = MarkkitBuilder::default();
        let mut g = Grid::new(&cfg);
        g.add(4, 2, "x".into());
        g.add(4, 3, "y".into());
        let t = g.into_table().unwrap();
        assert_eq!(t.header, vec!["C", "D"]);
        assert_eq!(t.rows, vec![vec!["x".to_string(), "y".to_string()]]);
    }

    #[test]
    fn dc_title_reads_and_normalizes() {
        let core = br#"<cp:coreProperties xmlns:cp="c" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title> Q3
  Budget &amp; Plan </dc:title></cp:coreProperties>"#;
        let b = Budget::new(&crate::Limits::default());
        assert_eq!(dc_title(core, 256, &b).as_deref(), Some("Q3 Budget & Plan"));
        assert_eq!(dc_title(b"<a><dc:title>  </dc:title></a>", 256, &b), None);
        assert_eq!(dc_title(b"<a></a>", 256, &b), None);
        assert_eq!(dc_title(b"\xff\xfe<<", 256, &b), None);
        let long = format!("<title>{}</title>", "x".repeat(5000));
        assert_eq!(
            dc_title(long.as_bytes(), 256, &b).unwrap().len(),
            MAX_TITLE_CHARS
        );
    }

    fn summary_info(codepage: u16, typ: u32, value: &[u8], count: u32) -> Vec<u8> {
        let mut d = vec![0u8; 48];
        d[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes());
        d[24..28].copy_from_slice(&1u32.to_le_bytes());
        d[44..48].copy_from_slice(&48u32.to_le_bytes());
        // Property set: size, count, 2 × (pid, offset), codepage, title.
        let mut set = Vec::new();
        set.extend_from_slice(&0u32.to_le_bytes());
        set.extend_from_slice(&2u32.to_le_bytes());
        set.extend_from_slice(&1u32.to_le_bytes());
        set.extend_from_slice(&24u32.to_le_bytes());
        set.extend_from_slice(&2u32.to_le_bytes());
        set.extend_from_slice(&32u32.to_le_bytes());
        set.extend_from_slice(&2u32.to_le_bytes());
        set.extend_from_slice(&u32::from(codepage).to_le_bytes());
        set.extend_from_slice(&typ.to_le_bytes());
        set.extend_from_slice(&count.to_le_bytes());
        set.extend_from_slice(value);
        d.extend_from_slice(&set);
        d
    }

    #[test]
    fn summary_title_decodes_codepages() {
        let d = summary_info(1252, 0x1E, b"Sales\0", 6);
        assert_eq!(summary_title(&d).as_deref(), Some("Sales"));
        let d = summary_info(1252, 0x1E, b"Caf\xe9\0", 5);
        assert_eq!(summary_title(&d).as_deref(), Some("Café"));
        let d = summary_info(65001, 0x1E, "Звіт\0".as_bytes(), 9);
        assert_eq!(summary_title(&d).as_deref(), Some("Звіт"));
        let wide: Vec<u8> = "Hi\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let d = summary_info(1200, 0x1F, &wide, 3);
        assert_eq!(summary_title(&d).as_deref(), Some("Hi"));
    }

    #[test]
    fn summary_title_rejects_malformed() {
        assert_eq!(summary_title(b""), None);
        assert_eq!(summary_title(&[0xFE, 0xFF, 0, 0]), None);
        // Length pointing past the stream.
        let d = summary_info(1252, 0x1E, b"abc", u32::MAX);
        assert_eq!(summary_title(&d), None);
        // Property offset pointing past the stream.
        let mut d = summary_info(1252, 0x1E, b"abc\0", 4);
        d[48 + 20..48 + 24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(summary_title(&d), None);
        // Section offset pointing past the stream.
        let mut d = summary_info(1252, 0x1E, b"abc\0", 4);
        d[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(summary_title(&d), None);
    }
}
