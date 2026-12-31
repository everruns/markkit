//! XLSX / XLSM (SpreadsheetML in an OPC ZIP) reader.
//!
//! Decisions:
//! - Own reader (replaced calamine): cached cell values only. Formulas are
//!   never evaluated, VBA (`vbaProject.bin`) and external links are never read.
//! - Only the parts the workbook references are read, each through
//!   [`ZipGuard`] (bounded decompression, total-size cap). Unreferenced
//!   entries are never decompressed.
//! - The workbook part is found through `_rels/.rels` (`officeDocument`),
//!   falling back to `xl/workbook.xml` when the package relationships are
//!   missing or dangling.
//! - Worksheets and shared strings are streamed ([`xmlstream`]): constant
//!   memory per cell, cells go straight into the capped grid, whatever
//!   `<dimension>` claims. Workbook, relationships and styles are small parts
//!   read with the [`crate::xml::Pull`] event reader (depth and node limits,
//!   no tree), keeping the tree lookups' first-match semantics.
//! - Cell positions come from `r="B3"`; cells or rows without one follow the
//!   previous position, like Excel. Columns past XFD or rows past 1 048 576 are
//!   dropped.
//! - Text keeps OOXML `_xHHHH_` escapes decoded; phonetic runs (`<rPh>`) are
//!   left out.

use std::collections::HashMap;

use quick_xml::events::Event;

use super::value::{NumKind, Value, builtin_kind, custom_kind};
use super::xmlstream::{self, attr, push_text, unescape_xstring};
use crate::archive::ZipGuard;
use crate::error::Error;
use crate::limits::Budget;
use crate::xml::{Pull, Tag, XmlError, each_child, find_first};

/// Excel's grid: 1 048 576 rows × 16 384 columns (XFD).
const MAX_ROW: u32 = 1_048_575;
const MAX_COL: u32 = 16_383;

fn err(msg: impl std::fmt::Display) -> Error {
    Error::SpreadsheetExtract(format!("XLSX: {msg}"))
}

#[derive(Debug)]
pub(crate) struct SheetRef {
    pub name: String,
    /// Archive path of the worksheet part; `None` for chart, dialog and macro
    /// sheets or a dangling relationship.
    pub part: Option<String>,
    pub visible: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Workbook {
    pub sheets: Vec<SheetRef>,
    pub is_1904: bool,
    strings: Vec<String>,
    xf_kinds: Vec<NumKind>,
}

const WORKSHEET_REL: &str = "/worksheet";
const OFFICE_DOC_REL: &str = "/officeDocument";
const SHARED_STRINGS_REL: &str = "/sharedStrings";
const STYLES_REL: &str = "/styles";

/// Resolve a relationship target against the directory of its source part.
fn resolve(base_dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// `(Id, Type, Target)` of internal relationships; malformed XML → empty.
fn read_rels(
    zip: &mut ZipGuard<'_>,
    part: &str,
    max_depth: usize,
    budget: &Budget,
) -> Result<Vec<(String, String, String)>, Error> {
    let Some(xml) = zip.read(&rels_path(part)).map_err(super::archive_err)? else {
        return Ok(Vec::new());
    };
    // Malformed or over-limit relationships read as none, as before.
    Ok(rels_list(&xml, max_depth, budget).unwrap_or_default())
}

/// Internal relationships of the first top-level `Relationships`.
fn rels_list(
    xml: &[u8],
    max_depth: usize,
    budget: &Budget,
) -> Result<Vec<(String, String, String)>, XmlError> {
    let mut out = Vec::new();
    let mut seen = false;
    each_child(&mut Pull::new(xml, max_depth, budget), |p, t| {
        if seen || t.local() != "Relationships" {
            return p.skip();
        }
        seen = true;
        each_child(p, |p, r| {
            if r.local() == "Relationship" {
                let external = r
                    .attr("TargetMode")
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"));
                if let (false, Some(id), Some(t), Some(target)) =
                    (external, r.attr("Id"), r.attr("Type"), r.attr("Target"))
                {
                    out.push((id.into_owned(), t.into_owned(), target.into_owned()));
                }
            }
            p.skip()
        })
    })?;
    Ok(out)
}

/// Path of the workbook part, for [`open`]. `None` when there is none.
pub(crate) fn workbook_part(
    zip: &mut ZipGuard<'_>,
    max_depth: usize,
    budget: &Budget,
) -> Result<Option<String>, Error> {
    let rels = read_rels(zip, "", max_depth, budget)?;
    let has = |zip: &ZipGuard<'_>, p: &str| zip.names().any(|n| n.eq_ignore_ascii_case(p));
    if let Some((_, _, t)) = rels.iter().find(|(_, t, _)| t.ends_with(OFFICE_DOC_REL)) {
        let p = resolve("", t);
        if p.to_ascii_lowercase().ends_with(".xml") && has(zip, &p) {
            return Ok(Some(p));
        }
    }
    Ok(has(zip, "xl/workbook.xml").then(|| "xl/workbook.xml".to_string()))
}

pub(crate) fn open(
    zip: &mut ZipGuard<'_>,
    part: &str,
    max_depth: usize,
    budget: &Budget,
) -> Result<Workbook, Error> {
    let a = super::archive_err;
    let xml = zip
        .read(part)
        .map_err(a)?
        .ok_or_else(|| err(format!("missing {part}")))?;
    let wbx = read_workbook_xml(&xml, max_depth, budget).map_err(|e| match e {
        XmlError::Limit(l) => Error::ResourceLimit(l),
        XmlError::Invalid(m) => err(m),
    })?;
    let dir = part.rsplit_once('/').map_or("", |(d, _)| d);
    let rels = read_rels(zip, part, max_depth, budget)?;
    let target = |suffix: &str| {
        // Deterministic choice if several match.
        let mut m: Vec<_> = rels
            .iter()
            .filter(|(_, t, _)| t.ends_with(suffix))
            .collect();
        m.sort();
        m.first().map(|(_, _, target)| resolve(dir, target))
    };

    let mut wb = Workbook {
        is_1904: wbx
            .date1904
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        ..Workbook::default()
    };
    for (name, rid, visible) in wbx.sheets {
        let part = rid.and_then(|rid| {
            rels.iter()
                .find(|(id, t, _)| *id == rid && t.ends_with(WORKSHEET_REL))
                .map(|(_, _, target)| resolve(dir, target))
        });
        wb.sheets.push(SheetRef {
            name,
            part,
            visible,
        });
    }
    let sst = target(SHARED_STRINGS_REL).unwrap_or_else(|| resolve(dir, "sharedStrings.xml"));
    if let Some(data) = zip.read(&sst).map_err(a)? {
        wb.strings = read_shared_strings(&data, budget)?;
    }
    let styles = target(STYLES_REL).unwrap_or_else(|| resolve(dir, "styles.xml"));
    if let Some(data) = zip.read(&styles).map_err(a)? {
        wb.xf_kinds = read_styles(&data, max_depth, budget);
    }
    Ok(wb)
}

/// Text of `<t>` elements under the current element, phonetic runs skipped.
/// Call right after its start tag; returns after its end tag.
fn read_rich_text(
    r: &mut quick_xml::Reader<&[u8]>,
    buf: &mut Vec<u8>,
    budget: &Budget,
    what: &str,
) -> Result<String, Error> {
    let mut out = String::new();
    let mut depth = 1usize;
    let mut in_t = false;
    loop {
        let ev = xmlstream::next(r, buf, budget, what)?;
        match &ev {
            Event::Start(e) => {
                depth += 1;
                match e.local_name().as_ref() {
                    "rPh" => {
                        xmlstream::skip(r, buf, budget, what)?;
                        depth -= 1;
                    }
                    "t" => in_t = true,
                    _ => {}
                }
            }
            Event::End(e) => {
                if e.local_name().as_ref() == "t" {
                    in_t = false;
                }
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Event::Eof => break,
            _ if in_t => push_text(&ev, &mut out),
            _ => {}
        }
    }
    Ok(unescape_xstring(&out).into_owned())
}

fn read_shared_strings(data: &[u8], budget: &Budget) -> Result<Vec<String>, Error> {
    let what = "sharedStrings.xml";
    let mut r = xmlstream::reader(data);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    loop {
        match xmlstream::next(&mut r, &mut buf, budget, what)? {
            Event::Start(e) if e.local_name().as_ref() == "si" => {
                out.push(read_rich_text(&mut r, &mut buf, budget, what)?);
            }
            Event::Empty(e) if e.local_name().as_ref() == "si" => out.push(String::new()),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// Number format kind per cell XF. Best effort: malformed styles → no dates.
fn read_styles(data: &[u8], max_depth: usize, budget: &Budget) -> Vec<NumKind> {
    styles_xml(data, max_depth, budget).unwrap_or_default()
}

/// First `styleSheet`: its first `numFmts` and first `cellXfs`.
fn styles_xml(data: &[u8], max_depth: usize, budget: &Budget) -> Result<Vec<NumKind>, XmlError> {
    let mut custom: Option<HashMap<u32, NumKind>> = None;
    let mut xfs: Option<Vec<u32>> = None;
    find_first(
        &mut Pull::new(data, max_depth, budget),
        "styleSheet",
        &mut |p, _| {
            each_child(p, |p, t| match t.local() {
                "numFmts" if custom.is_none() => {
                    let mut m = HashMap::new();
                    each_child(p, |p, e| {
                        if e.local() == "numFmt"
                            && let Some(id) = e.attr("numFmtId").and_then(|v| v.trim().parse().ok())
                            && let Some(code) = e.attr("formatCode")
                        {
                            m.insert(id, custom_kind(&code));
                        }
                        p.skip()
                    })?;
                    custom = Some(m);
                    Ok(())
                }
                "cellXfs" if xfs.is_none() => {
                    let mut v = Vec::new();
                    each_child(p, |p, e| {
                        if e.local() == "xf" {
                            v.push(
                                e.attr("numFmtId")
                                    .and_then(|v| v.trim().parse().ok())
                                    .unwrap_or(0),
                            );
                        }
                        p.skip()
                    })?;
                    xfs = Some(v);
                    Ok(())
                }
                _ => p.skip(),
            })
        },
    )?;
    let custom = custom.unwrap_or_default();
    Ok(xfs
        .unwrap_or_default()
        .into_iter()
        .map(|id| custom.get(&id).copied().unwrap_or_else(|| builtin_kind(id)))
        .collect())
}

/// What the workbook part says about sheets.
#[derive(Default)]
struct WorkbookXml {
    date1904: Option<String>,
    /// `(name, r:id, visible)` in order.
    sheets: Vec<(String, Option<String>, bool)>,
}

/// The first `workbook` element anywhere (document order) or, when there is
/// none, the top level stands in for it: its first `workbookPr` and first
/// `sheets` child.
fn read_workbook_xml(
    xml: &[u8],
    max_depth: usize,
    budget: &Budget,
) -> Result<WorkbookXml, XmlError> {
    let mut found: Option<WorkbookXml> = None;
    let mut top = WorkbookXml::default();
    let (mut top_pr, mut top_sheets) = (false, false);
    let mut p = Pull::new(xml, max_depth, budget);
    each_child(&mut p, |p, t| {
        if found.is_some() {
            return p.skip();
        }
        match t.local() {
            "workbook" => {
                found = Some(workbook_children(p)?);
                Ok(())
            }
            "workbookPr" if !top_pr => {
                top_pr = true;
                top.date1904 = t.attr("date1904").map(|v| v.into_owned());
                find_workbook(p, &mut found)
            }
            "sheets" if !top_sheets => {
                top_sheets = true;
                each_child(p, |p, s| {
                    if found.is_some() {
                        return p.skip();
                    }
                    if s.local() == "workbook" {
                        found = Some(workbook_children(p)?);
                        return Ok(());
                    }
                    if s.local() == "sheet" {
                        top.sheets.push(sheet_entry(&s));
                    }
                    find_workbook(p, &mut found)
                })
            }
            _ => find_workbook(p, &mut found),
        }
    })?;
    Ok(found.unwrap_or(top))
}

/// Preorder search for `workbook` inside the element just started.
fn find_workbook(p: &mut Pull<'_, '_>, found: &mut Option<WorkbookXml>) -> Result<(), XmlError> {
    if found.is_some() {
        return p.skip();
    }
    let mut hit = None;
    if find_first(p, "workbook", &mut |p, _| {
        hit = Some(workbook_children(p)?);
        Ok(())
    })? {
        *found = hit;
    }
    Ok(())
}

fn workbook_children(p: &mut Pull<'_, '_>) -> Result<WorkbookXml, XmlError> {
    let mut wb = WorkbookXml::default();
    let (mut pr, mut sheets) = (false, false);
    each_child(p, |p, t| match t.local() {
        "workbookPr" if !pr => {
            pr = true;
            wb.date1904 = t.attr("date1904").map(|v| v.into_owned());
            p.skip()
        }
        "sheets" if !sheets => {
            sheets = true;
            each_child(p, |p, s| {
                if s.local() == "sheet" {
                    wb.sheets.push(sheet_entry(&s));
                }
                p.skip()
            })
        }
        _ => p.skip(),
    })?;
    Ok(wb)
}

fn sheet_entry(s: &Tag<'_>) -> (String, Option<String>, bool) {
    (
        s.attr("name").unwrap_or_default().into_owned(),
        s.attr_prefixed("id").map(|v| v.into_owned()),
        !matches!(s.attr("state").as_deref(), Some("hidden" | "veryHidden")),
    )
}

/// `"B3"` → `(row 2, col 1)`; `None` when malformed or outside the grid.
fn cell_ref(s: &str) -> Option<(u32, u32)> {
    let s = s.trim().trim_start_matches('$');
    let split = s.find(|c: char| !c.is_ascii_alphabetic())?;
    let (letters, rest) = s.split_at(split);
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let mut col = 0u32;
    for b in letters.bytes() {
        col = col * 26 + u32::from(b.to_ascii_uppercase() - b'A' + 1);
    }
    let row: u32 = rest.trim_start_matches('$').parse().ok()?;
    (row >= 1 && row - 1 <= MAX_ROW && col - 1 <= MAX_COL).then(|| (row - 1, col - 1))
}

#[derive(Default)]
struct CellState {
    style: Option<usize>,
    typ: Option<String>,
    value: Option<String>,
    inline: Option<String>,
}

impl Workbook {
    fn kind(&self, style: Option<usize>) -> NumKind {
        style
            .and_then(|s| self.xf_kinds.get(s).copied())
            .unwrap_or(NumKind::Number)
    }

    fn value(&self, c: CellState) -> Option<Value> {
        let v = c.value.unwrap_or_default();
        let v = v.as_str();
        Some(match c.typ.as_deref() {
            Some("inlineStr" | "is") => Value::Text(c.inline?),
            Some("s") => {
                let idx: usize = v.trim().parse().ok()?;
                Value::Text(self.strings.get(idx)?.clone())
            }
            Some("b") => {
                let t = v.trim();
                Value::Bool(if t.eq_ignore_ascii_case("true") {
                    true
                } else if t.eq_ignore_ascii_case("false") {
                    false
                } else {
                    t.parse::<f64>().ok()? != 0.0
                })
            }
            Some("d") => Value::IsoDate(v.trim().to_string()),
            Some("e") => Value::Error(v.to_string()),
            Some("str") => Value::Text(unescape_xstring(v).into_owned()),
            Some("n") | None => {
                if v.trim().is_empty() {
                    return c.inline.map(Value::Text);
                }
                match v.trim().parse::<f64>() {
                    Ok(n) => self.kind(c.style).apply(n),
                    // No explicit type: keep the raw text.
                    Err(_) if c.typ.is_none() => Value::Text(v.to_string()),
                    Err(_) => return None,
                }
            }
            Some(_) => return None,
        })
    }

    /// Stream a worksheet part's cached cell values as `(row, col, value)`.
    pub(crate) fn read_sheet(
        &self,
        data: &[u8],
        budget: &Budget,
        emit: &mut dyn FnMut(u32, u32, Value) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let what = "worksheet";
        let mut r = xmlstream::reader(data);
        let mut buf = Vec::new();
        let mut in_data = false;
        // Next row / column when a row or cell has no `r` attribute.
        let mut row: Option<u32> = None;
        let mut next_row = 0u32;
        let mut next_col = 0u32;
        let mut cell: Option<(u32, u32, CellState)> = None;
        let mut in_v = false;
        loop {
            let ev = xmlstream::next(&mut r, &mut buf, budget, what)?;
            match &ev {
                Event::Start(e) | Event::Empty(e) => {
                    let empty = matches!(ev, Event::Empty(_));
                    match e.local_name().as_ref() {
                        "sheetData" => in_data = !empty,
                        "row" if in_data => {
                            let rr = attr(e, "r")
                                .and_then(|v| v.trim().parse::<u32>().ok())
                                .filter(|&n| n >= 1)
                                .map_or(next_row, |n| n - 1);
                            row = Some(rr);
                            next_row = rr.saturating_add(1);
                            next_col = 0;
                        }
                        "c" if in_data => {
                            let cur_row = row.unwrap_or(next_row);
                            let (rr, cc) = match attr(e, "r") {
                                Some(a) => match cell_ref(&a) {
                                    Some(p) => p,
                                    None => {
                                        // Malformed reference: skip the cell.
                                        if !empty {
                                            xmlstream::skip(&mut r, &mut buf, budget, what)?;
                                        }
                                        continue;
                                    }
                                },
                                None => (cur_row, next_col),
                            };
                            next_col = cc.saturating_add(1);
                            if row.is_none() {
                                next_row = rr.saturating_add(1);
                            }
                            let state = CellState {
                                style: attr(e, "s").and_then(|v| v.trim().parse().ok()),
                                typ: attr(e, "t").map(|t| t.trim().to_string()),
                                ..CellState::default()
                            };
                            if !empty {
                                cell = Some((rr, cc, state));
                            }
                        }
                        "v" if !empty => {
                            if let Some((_, _, c)) = cell.as_mut() {
                                c.value = Some(String::new());
                                in_v = true;
                            }
                        }
                        "is" if !empty => {
                            if cell.is_some() {
                                let text = read_rich_text(&mut r, &mut buf, budget, what)?;
                                if let Some((_, _, c)) = cell.as_mut() {
                                    c.inline = Some(text);
                                }
                            }
                        }
                        "f" if !empty => xmlstream::skip(&mut r, &mut buf, budget, what)?,
                        _ => {}
                    }
                }
                Event::End(e) => match e.local_name().as_ref() {
                    "v" => in_v = false,
                    "c" => {
                        in_v = false;
                        if let Some((rr, cc, state)) = cell.take()
                            && let Some(v) = self.value(state)
                        {
                            emit(rr, cc, v)?;
                        }
                    }
                    "row" => row = None,
                    "sheetData" => break,
                    _ => {}
                },
                Event::Eof => break,
                _ if in_v => {
                    if let Some((_, _, c)) = cell.as_mut()
                        && let Some(v) = c.value.as_mut()
                    {
                        push_text(&ev, v);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;

    fn wb_xml(xml: &str) -> Result<WorkbookXml, XmlError> {
        read_workbook_xml(xml.as_bytes(), 64, &Budget::new(&Limits::default()))
    }

    fn names(w: &WorkbookXml) -> Vec<&str> {
        w.sheets.iter().map(|s| s.0.as_str()).collect()
    }

    #[test]
    fn workbook_part_keeps_tree_lookup_semantics() {
        // First `workbook` in document order wins, even nested or after a
        // top-level `sheets`; only its first `sheets` / `workbookPr` count.
        let w = wb_xml(
            r#"<x><sheets><sheet name="top"/></sheets><y><workbook><workbookPr date1904="1"/><sheets><sheet name="a" r:id="r1" state="hidden"/><other/><sheet name="b"/></sheets><sheets><sheet name="c"/></sheets><workbookPr date1904="0"/></workbook></y><workbook><sheets><sheet name="late"/></sheets></workbook></x>"#,
        )
        .unwrap();
        assert_eq!(names(&w), ["a", "b"]);
        assert_eq!(w.date1904.as_deref(), Some("1"));
        assert_eq!(w.sheets[0].1.as_deref(), Some("r1"));
        assert!(!w.sheets[0].2 && w.sheets[1].2);
        // A `workbook` inside the top-level `sheets` still wins.
        let w = wb_xml(r#"<sheets><sheet name="top"/><workbook><sheets><sheet name="in"/></sheets></workbook></sheets>"#).unwrap();
        assert_eq!(names(&w), ["in"]);
        // No `workbook` at all: the top level stands in (first of each).
        let w = wb_xml(r#"<workbookPr date1904="true"/><sheets><sheet name="s1"/></sheets><sheets><sheet name="s2"/></sheets>"#).unwrap();
        assert_eq!(names(&w), ["s1"]);
        assert_eq!(w.date1904.as_deref(), Some("true"));
        // Malformed after the sheets is still an error, as with the tree.
        assert!(
            wb_xml(r#"<workbook><sheets><sheet name="a"/></sheets></workbook><x a="1"#).is_err()
        );
    }

    #[test]
    fn styles_part_first_style_sheet_first_lists() {
        let b = Budget::new(&Limits::default());
        let xml = r#"<w><styleSheet><numFmts><numFmt numFmtId="200" formatCode="yyyy-mm-dd"/></numFmts><cellXfs><xf numFmtId="200"/><xf/><xf numFmtId="14"/></cellXfs><cellXfs><xf numFmtId="14"/></cellXfs></styleSheet><styleSheet><cellXfs/></styleSheet></w>"#;
        let kinds = read_styles(xml.as_bytes(), 64, &b);
        assert_eq!(kinds.len(), 3);
        assert_eq!(kinds[0], custom_kind("yyyy-mm-dd"));
        assert_eq!(kinds[1], builtin_kind(0));
        assert_eq!(kinds[2], builtin_kind(14));
        // Malformed or over the nesting cap: no styles.
        assert!(
            read_styles(
                b"<styleSheet><cellXfs><xf/></cellXfs></styleSheet><a b='1",
                64,
                &b
            )
            .is_empty()
        );
        assert!(read_styles(xml.as_bytes(), 2, &b).is_empty());
    }

    #[test]
    fn relationships_first_top_level_internal_only() {
        let b = Budget::new(&Limits::default());
        let xml = r#"<Relationships><Relationship Id="r1" Type="t" Target="a.xml"/><Relationship Id="r2" Type="t" Target="http://x" TargetMode="External"/><g><Relationship Id="r3" Type="t" Target="nested.xml"/></g><Relationship Id="r4" Type="t"/></Relationships><Relationships><Relationship Id="r5" Type="t" Target="b.xml"/></Relationships>"#;
        let r = rels_list(xml.as_bytes(), 64, &b).unwrap();
        assert_eq!(r, vec![("r1".into(), "t".into(), "a.xml".into())]);
        assert!(
            rels_list(
                b"<Relationships><Relationship Id='a' Type='t' Target='x'/></Relationships><",
                64,
                &b
            )
            .is_err()
        );
    }

    fn cells(wb: &Workbook, xml: &str) -> Vec<(u32, u32, Value)> {
        let budget = Budget::new(&Limits::default());
        let mut out = Vec::new();
        wb.read_sheet(xml.as_bytes(), &budget, &mut |r, c, v| {
            out.push((r, c, v));
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn cell_refs() {
        assert_eq!(cell_ref("A1"), Some((0, 0)));
        assert_eq!(cell_ref("$B$3"), Some((2, 1)));
        assert_eq!(cell_ref("XFD1048576"), Some((1_048_575, 16_383)));
        assert_eq!(cell_ref("XFE1"), None);
        assert_eq!(cell_ref("A1048577"), None);
        assert_eq!(cell_ref("A0"), None);
        assert_eq!(cell_ref("AAAA1"), None);
        assert_eq!(cell_ref("1A"), None);
        assert_eq!(cell_ref(""), None);
    }

    #[test]
    fn cell_types() {
        let wb = Workbook {
            strings: vec!["shared".into()],
            xf_kinds: vec![NumKind::Number, NumKind::DateTime],
            ..Workbook::default()
        };
        let xml = r#"<worksheet><sheetData><row r="1">
            <c r="A1" t="s"><v>0</v></c>
            <c r="B1"><v>2.5</v></c>
            <c r="C1" s="1"><v>44927</v></c>
            <c r="D1" t="b"><v>1</v></c>
            <c r="D2" t="b"><v>True</v></c>
            <c r="D3" t="b"><v>banana</v></c>
            <c r="D4" t="b"><v></v></c>
            <c r="E1" t="e"><v>#DIV/0!</v></c>
            <c r="F1" t="str"><f>A1</f><v>a_x000D_b</v></c>
            <c r="G1" t="inlineStr"><is><r><t>in</t></r><r><t>line</t></r><rPh><t>x</t></rPh></is></c>
            <c r="H1" t="d"><v>2024-01-02T03:04:05</v></c>
            <c r="I1" t="s"><v>9</v></c>
            <c r="J1" t="n"><v>oops</v></c>
            <c r="K1"><v>raw</v></c>
            <c r="L1" t="zz"><v>1</v></c>
            <c r="M1"/>
            </row></sheetData></worksheet>"#;
        let got = cells(&wb, xml);
        let vals: Vec<_> = got.iter().map(|(_, c, v)| (*c, v.clone())).collect();
        assert_eq!(
            vals,
            vec![
                (0, Value::Text("shared".into())),
                (1, Value::Number(2.5)),
                (2, Value::DateTime(44927.0)),
                (3, Value::Bool(true)),
                (3, Value::Bool(true)),
                (4, Value::Error("#DIV/0!".into())),
                (5, Value::Text("a\rb".into())),
                (6, Value::Text("inline".into())),
                (7, Value::IsoDate("2024-01-02T03:04:05".into())),
                (10, Value::Text("raw".into())),
            ]
        );
    }

    #[test]
    fn positions_without_references() {
        let wb = Workbook::default();
        let xml = r#"<worksheet><sheetData>
            <row><c><v>1</v></c><c><v>2</v></c></row>
            <row r="5"><c r="C5"><v>3</v></c><c><v>4</v></c></row>
            <row><c><v>5</v></c></row>
            <row><c r="Q"><v>6</v></c></row>
            </sheetData></worksheet>"#;
        let pos: Vec<_> = cells(&wb, xml).iter().map(|(r, c, _)| (*r, *c)).collect();
        assert_eq!(pos, vec![(0, 0), (0, 1), (4, 2), (4, 3), (5, 0)]);
    }

    #[test]
    fn entities_are_not_expanded() {
        let wb = Workbook::default();
        let xml = r#"<!DOCTYPE x [<!ENTITY e "boom">]><worksheet><sheetData><row>
            <c t="str"><v>&e;&amp;&#65;</v></c></row></sheetData></worksheet>"#;
        let got = cells(&wb, xml);
        assert_eq!(got[0].2, Value::Text("&A".into()));
    }

    #[test]
    fn malformed_xml_errors() {
        let wb = Workbook::default();
        let budget = Budget::new(&Limits::default());
        let res = wb.read_sheet(
            b"<worksheet><sheetData><row><c><v>1</v></c></row>",
            &budget,
            &mut |_, _, _| Ok(()),
        );
        // Unterminated documents end at EOF without error; garbage tags error.
        assert!(res.is_ok());
        let res = wb.read_sheet(
            b"<worksheet><sheetData><<</",
            &budget,
            &mut |_, _, _| Ok(()),
        );
        assert!(res.is_err());
    }

    #[test]
    fn styles_classify_number_formats() {
        let budget = Budget::new(&Limits::default());
        let xml = br#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/>
            <numFmt numFmtId="165" formatCode="[h]:mm"/></numFmts>
            <cellXfs><xf numFmtId="0"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="14"/><xf/></cellXfs></styleSheet>"#;
        assert_eq!(
            read_styles(xml, 64, &budget),
            vec![
                NumKind::Number,
                NumKind::DateTime,
                NumKind::Duration,
                NumKind::DateTime,
                NumKind::Number
            ]
        );
    }

    #[test]
    fn shared_strings_rich_and_phonetic() {
        let budget = Budget::new(&Limits::default());
        let xml = br#"<sst><si><t>a</t></si><si/><si><r><t>b</t></r><r><t xml:space="preserve"> c</t></r><rPh><t>p</t></rPh></si></sst>"#;
        assert_eq!(
            read_shared_strings(xml, &budget).unwrap(),
            vec!["a", "", "b c"]
        );
    }

    #[test]
    fn relationship_targets_resolve() {
        assert_eq!(
            resolve("xl", "worksheets/sheet1.xml"),
            "xl/worksheets/sheet1.xml"
        );
        assert_eq!(resolve("xl", "/xl/s.xml"), "xl/s.xml");
        assert_eq!(resolve("xl", "../../../x.xml"), "x.xml");
        assert_eq!(rels_path("xl/workbook.xml"), "xl/_rels/workbook.xml.rels");
        assert_eq!(rels_path(""), "_rels/.rels");
    }
}
