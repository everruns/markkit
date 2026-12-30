//! ODS (OpenDocument spreadsheet) reader: `content.xml` in an ODF ZIP.
//!
//! Decisions:
//! - Own streaming reader (replaced calamine): one pass over `content.xml`,
//!   cached values only, formulas never evaluated. No dense grid: cells go
//!   straight into the capped grid of the sink.
//! - Row and column repeats (`number-rows-repeated`, `number-columns-repeated`)
//!   are expanded only for non-empty cells, never for blank runs, and stop at
//!   the ODF/Excel grid (1 048 576 × 16 384). Every expanded cell is a cell
//!   for `max_spreadsheet_cells`, so a short file cannot fan out.
//! - Hidden sheets: a table whose automatic style sets `table:display="false"`.
//! - Values follow `office:value-type`: numbers from `office:value`, dates as
//!   ISO text, times (`PT…`) and strings as text, errors as their display text.
//!   Cell text joins paragraphs with newlines; `text:s` expands to at most
//!   [`MAX_CELL_SPACES`] spaces per cell; annotations are left out.

use std::collections::HashSet;

use quick_xml::events::{BytesStart, Event};

use super::SheetSink;
use super::value::Value;
use super::xmlstream::{self, attr, push_text};
use crate::error::Error;
use crate::limits::Budget;

const MAX_ROWS: u32 = 1_048_576;
const MAX_COLS: u32 = 16_384;
/// Cap on spaces `text:s` may add to one cell.
const MAX_CELL_SPACES: usize = 1024;
const WHAT: &str = "ODS content.xml";

fn repeat(e: &BytesStart<'_>, name: &str) -> u32 {
    attr(e, name)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .max(1)
}

/// What a cell element says about its value before its content is read.
enum Pending {
    Done(Option<Value>),
    /// Value is the element's text: string (`false`) or error (`true`).
    Content {
        error: bool,
    },
}

fn cell_value(e: &BytesStart<'_>) -> Pending {
    let typ = attr(e, "value-type");
    let error = typ.as_deref() == Some("error")
        || e.attributes()
            .with_checks(false)
            .flatten()
            .any(|a| a.key.as_ref() == "calcext:value-type" && a.value.as_ref() == "error");
    let num = || attr(e, "value").and_then(|v| v.trim().parse::<f64>().ok());
    let v = match typ.as_deref() {
        _ if error => {
            return match attr(e, "string-value").filter(|s| !s.is_empty()) {
                Some(s) => Pending::Done(Some(Value::Error(s.into_owned()))),
                None => Pending::Content { error: true },
            };
        }
        Some("float" | "percentage" | "currency") => num().map(Value::Number),
        Some("date") => attr(e, "date-value").map(|s| Value::IsoDate(s.trim().to_string())),
        Some("time") => attr(e, "time-value").map(|s| Value::Text(s.trim().to_string())),
        Some("boolean") => {
            attr(e, "boolean-value").map(|s| Value::Bool(matches!(s.trim(), "true" | "TRUE" | "1")))
        }
        Some("string") => match attr(e, "string-value") {
            Some(s) => Some(Value::Text(s.into_owned())),
            None => return Pending::Content { error: false },
        },
        _ => num().map(Value::Number),
    };
    Pending::Done(v)
}

/// Cell text: call after the cell's start tag; returns after its end tag.
fn cell_text(
    r: &mut quick_xml::Reader<&[u8]>,
    buf: &mut Vec<u8>,
    budget: &Budget,
) -> Result<String, Error> {
    let mut s = String::new();
    let mut first_p = true;
    let mut spaces = 0usize;
    let mut depth = 1usize;
    loop {
        let ev = xmlstream::next(r, buf, budget, WHAT)?;
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(ev, Event::Empty(_));
                match e.local_name().as_ref() {
                    "annotation" if !empty => {
                        xmlstream::skip(r, buf, budget, WHAT)?;
                        continue;
                    }
                    "p" => {
                        if !first_p {
                            s.push('\n');
                        }
                        first_p = false;
                    }
                    "s" => {
                        let n = attr(e, "c")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1);
                        let n = n.min(MAX_CELL_SPACES - spaces);
                        s.extend(std::iter::repeat_n(' ', n));
                        spaces += n;
                    }
                    "tab" => s.push('\t'),
                    "line-break" => s.push('\n'),
                    _ => {}
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return Ok(s);
                }
            }
            Event::Eof => return Ok(s),
            _ => push_text(&ev, &mut s),
        }
    }
}

/// Open row: repeat count, next column, non-empty `(column, value)` cells.
type Row = (u32, u32, Vec<(u32, Value)>);

/// Read every table of `content.xml` into `sink`.
pub(crate) fn read(content: &[u8], budget: &Budget, sink: &mut dyn SheetSink) -> Result<(), Error> {
    let mut r = xmlstream::reader(content);
    let mut buf = Vec::new();
    let mut hidden_styles: HashSet<String> = HashSet::new();
    let mut style: Option<String> = None;
    // Inside an included table: next row index.
    let mut table: Option<u32> = None;
    // Inside a row: (repeat, next column, non-empty cells).
    let mut row: Option<Row> = None;
    loop {
        let ev = xmlstream::next(&mut r, &mut buf, budget, WHAT)?;
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(ev, Event::Empty(_));
                match e.local_name().as_ref() {
                    "style" if table.is_none() => {
                        style = attr(e, "name").map(|s| s.into_owned());
                    }
                    "table-properties" if table.is_none() => {
                        if attr(e, "display").is_some_and(|d| d.trim() == "false")
                            && let Some(s) = style.clone()
                        {
                            hidden_styles.insert(s);
                        }
                    }
                    "table" if table.is_none() && !empty => {
                        let name = attr(e, "name").map(|s| s.into_owned()).unwrap_or_default();
                        let visible = attr(e, "style-name")
                            .is_none_or(|s| !hidden_styles.contains(s.as_ref()));
                        if sink.begin(&name, visible) {
                            table = Some(0);
                        } else {
                            xmlstream::skip(&mut r, &mut buf, budget, WHAT)?;
                        }
                    }
                    "table-row" if table.is_some() && row.is_none() => {
                        let rep = repeat(e, "number-rows-repeated");
                        if empty {
                            if let Some(next) = table.as_mut() {
                                *next = next.saturating_add(rep).min(MAX_ROWS);
                            }
                        } else {
                            row = Some((rep, 0, Vec::new()));
                        }
                    }
                    "table-cell" | "covered-table-cell" if row.is_some() => {
                        let rep = repeat(e, "number-columns-repeated");
                        let pending = cell_value(e);
                        let v = match pending {
                            Pending::Done(v) => {
                                if !empty {
                                    xmlstream::skip(&mut r, &mut buf, budget, WHAT)?;
                                }
                                v
                            }
                            Pending::Content { error } => {
                                let text = if empty {
                                    String::new()
                                } else {
                                    cell_text(&mut r, &mut buf, budget)?
                                };
                                Some(if error {
                                    Value::Error(text)
                                } else {
                                    Value::Text(text)
                                })
                            }
                        };
                        if let Some((_, col, cells)) = row.as_mut() {
                            let end = col.saturating_add(rep).min(MAX_COLS);
                            if let Some(v) =
                                v.filter(|v| !matches!(v, Value::Text(t) if t.is_empty()))
                            {
                                for c in *col..end {
                                    cells.push((c, v.clone()));
                                }
                            }
                            *col = end;
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "style" => style = None,
                "table-row" => {
                    if let (Some((rep, _, cells)), Some(next)) = (row.take(), table.as_mut()) {
                        let end = next.saturating_add(rep).min(MAX_ROWS);
                        if !cells.is_empty() {
                            for rr in *next..end {
                                if budget.expired() {
                                    return Err(budget.timeout_error());
                                }
                                for (c, v) in &cells {
                                    sink.cell(rr, *c, v.clone())?;
                                }
                            }
                        }
                        *next = end;
                    }
                }
                "table" if table.is_some() => {
                    table = None;
                    row = None;
                    sink.end();
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if table.is_some() {
        sink.end();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{LimitExceeded, LimitKind, Limits};

    #[derive(Default)]
    struct Rec {
        sheets: Vec<(String, bool)>,
        cells: Vec<(u32, u32, Value)>,
        counted: u64,
        max: u64,
    }

    impl SheetSink for Rec {
        fn begin(&mut self, name: &str, visible: bool) -> bool {
            self.sheets.push((name.to_string(), visible));
            visible
        }
        fn cell(&mut self, r: u32, c: u32, v: Value) -> Result<(), Error> {
            self.counted += 1;
            if self.max > 0 && self.counted > self.max {
                return Err(LimitExceeded::new(LimitKind::MaxSpreadsheetCells, "x").into());
            }
            self.cells.push((r, c, v));
            Ok(())
        }
        fn end(&mut self) {}
        fn fail(&mut self, _: &str, _: Error) {}
    }

    fn run(xml: &str, max: u64) -> (Rec, Result<(), Error>) {
        let budget = Budget::new(&Limits::default());
        let mut rec = Rec {
            max,
            ..Rec::default()
        };
        let res = read(xml.as_bytes(), &budget, &mut rec);
        (rec, res)
    }

    #[test]
    fn values_and_text() {
        let xml = r#"<office:document-content><office:body><office:spreadsheet>
          <table:table table:name="S"><table:table-row>
            <table:table-cell office:value-type="float" office:value="1.5"/>
            <table:table-cell office:value-type="string"><text:p>a<text:s text:c="2"/>b</text:p><text:p>c<text:tab/>d</text:p><office:annotation><text:p>note</text:p></office:annotation></table:table-cell>
            <table:table-cell office:value-type="date" office:date-value="2024-01-02T03:04:05"/>
            <table:table-cell office:value-type="time" office:time-value="PT01H00M00S"/>
            <table:table-cell office:value-type="boolean" office:boolean-value="true"/>
            <table:table-cell office:value-type="string" calcext:value-type="error" office:string-value=""><text:p>#DIV/0!</text:p></table:table-cell>
            <table:table-cell office:value-type="percentage" office:value="0.5"/>
            <table:table-cell office:value-type="string" office:string-value="sv"/>
            <table:table-cell table:number-columns-repeated="3"/>
            <table:table-cell office:value-type="float" office:value="x"/>
          </table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let (rec, res) = run(xml, 0);
        res.unwrap();
        let vals: Vec<_> = rec.cells.iter().map(|(_, c, v)| (*c, v.clone())).collect();
        assert_eq!(
            vals,
            vec![
                (0, Value::Number(1.5)),
                (1, Value::Text("a  b\nc\td".into())),
                (2, Value::IsoDate("2024-01-02T03:04:05".into())),
                (3, Value::Text("PT01H00M00S".into())),
                (4, Value::Bool(true)),
                (5, Value::Error("#DIV/0!".into())),
                (6, Value::Number(0.5)),
                (7, Value::Text("sv".into())),
            ]
        );
    }

    #[test]
    fn repeats_expand_non_empty_cells_only() {
        let xml = r#"<table:table table:name="S">
          <table:table-row table:number-rows-repeated="2"><table:table-cell table:number-columns-repeated="2" office:value-type="float" office:value="7"/></table:table-row>
          <table:table-row table:number-rows-repeated="1000000"><table:table-cell table:number-columns-repeated="16384"/></table:table-row>
          <table:table-row><table:table-cell office:value-type="float" office:value="1"/></table:table-row>
        </table:table>"#;
        let (rec, res) = run(xml, 0);
        res.unwrap();
        let pos: Vec<_> = rec.cells.iter().map(|(r, c, _)| (*r, *c)).collect();
        assert_eq!(pos, vec![(0, 0), (0, 1), (1, 0), (1, 1), (1_000_002, 0)]);
        assert_eq!(rec.counted, 5);
    }

    #[test]
    fn repeat_bomb_hits_cell_limit() {
        let xml = r#"<table:table table:name="S">
          <table:table-row table:number-rows-repeated="1048576"><table:table-cell table:number-columns-repeated="16384" office:value-type="float" office:value="1"/></table:table-row>
        </table:table>"#;
        let (_, res) = run(xml, 100_000);
        assert!(matches!(res, Err(Error::ResourceLimit(_))), "{res:?}");
    }

    #[test]
    fn hidden_tables_by_style() {
        let xml = r#"<office:document-content><office:automatic-styles>
            <style:style style:name="ta2" style:family="table"><style:table-properties table:display="false"/></style:style>
          </office:automatic-styles><office:body><office:spreadsheet>
          <table:table table:name="Hidden" table:style-name="ta2"><table:table-row><table:table-cell office:value-type="float" office:value="1"/></table:table-row></table:table>
          <table:table table:name="Shown"><table:table-row><table:table-cell office:value-type="float" office:value="2"/></table:table-row></table:table>
        </office:spreadsheet></office:body></office:document-content>"#;
        let (rec, res) = run(xml, 0);
        res.unwrap();
        assert_eq!(
            rec.sheets,
            vec![("Hidden".into(), false), ("Shown".into(), true)]
        );
        assert_eq!(rec.cells, vec![(0, 0, Value::Number(2.0))]);
    }

    #[test]
    fn spaces_are_capped() {
        let xml = r#"<table:table table:name="S"><table:table-row><table:table-cell office:value-type="string"><text:p><text:s text:c="4294967295"/>x</text:p></table:table-cell></table:table-row></table:table>"#;
        let (rec, res) = run(xml, 0);
        res.unwrap();
        let Value::Text(t) = &rec.cells[0].2 else {
            panic!()
        };
        assert_eq!(t.len(), MAX_CELL_SPACES + 1);
    }
}
