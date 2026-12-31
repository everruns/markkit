//! CSV / TSV input → one GFM table.
//!
//! Decisions:
//! - Always compiled, hand-written RFC 4180 reader (no dependency). Like plain
//!   text, selected only by content type or extension, never sniffed.
//! - Delimiter: tab for TSV; for CSV the candidate (`,` `;` `\t` `|`) seen most
//!   often outside quotes in the first record, default `,`.
//! - Quoted fields may span lines and use `""` escapes. A stray quote inside an
//!   unquoted field is literal; an unterminated quote takes the rest of the
//!   input as one field and emits `malformed_csv`.
//! - First non-empty record is the header; fully empty records are dropped;
//!   short rows are padded. Cells are trimmed and kept raw in the IR; the
//!   renderer escapes pipes and flattens line breaks in table context (S17).
//! - Bounded by `max_sheet_rows` / `max_sheet_cols`: the reader stops after the
//!   row cap and never stores columns past the column cap (`truncated_table`).
//!   Each record ticks the call's `timeout` budget.

use crate::config::MarkkitBuilder;
use crate::ir::{Document, Node, TableCell};
use crate::limits::Budget;

/// Parsed CSV/TSV document.
pub(crate) struct CsvOutput {
    pub doc: Document,
    pub warnings: Vec<crate::extract::Warning>,
    /// Data rows (header excluded).
    pub rows: usize,
    /// 1 when a table was produced, else 0.
    pub tables: usize,
}

/// Parse delimited text. `tab` forces the TSV delimiter.
pub(crate) fn parse(
    text: &str,
    tab: bool,
    config: &MarkkitBuilder,
    budget: &Budget,
) -> crate::Result<CsvOutput> {
    let delim = if tab { '\t' } else { sniff_delimiter(text) };
    let max_cols = config.limits.max_sheet_cols.max(1);
    let max_rows = config.limits.max_sheet_rows;
    let mut warnings = Vec::new();

    let mut reader = Reader::new(text, delim, max_cols);
    let mut records: Vec<Vec<TableCell>> = Vec::new();
    let mut truncated_rows = false;
    // One field buffer reused for every record; its strings move into cells.
    let mut rec: Vec<String> = Vec::new();
    while reader.next_record_into(&mut rec) {
        if budget.expired() {
            return Err(budget.timeout_error());
        }
        if rec.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        // Header + `max_rows` data rows.
        if records.len() > max_rows {
            truncated_rows = true;
            break;
        }
        let mut cells = Vec::with_capacity(rec.len());
        cells.extend(rec.drain(..).map(|mut f| {
            trim_in_place(&mut f);
            TableCell::new(if f.is_empty() {
                vec![]
            } else {
                vec![Node::Text(f)]
            })
        }));
        records.push(cells);
    }
    if reader.unterminated {
        warnings.push(crate::extract::Warning::new(
            crate::extract::WarningCode::MalformedCsv,
            "unterminated quoted field",
        ));
    }
    if truncated_rows {
        warnings.push(crate::extract::Warning::new(
            crate::extract::WarningCode::TruncatedTable,
            format!("table truncated to {max_rows} rows"),
        ));
    }
    if reader.truncated_cols {
        warnings.push(crate::extract::Warning::new(
            crate::extract::WarningCode::TruncatedTable,
            format!("table truncated to {max_cols} columns"),
        ));
    }

    let width = records.iter().map(Vec::len).max().unwrap_or(0);
    let mut rows = records.into_iter().map(|mut cells| {
        cells.resize_with(width, || TableCell::new(vec![]));
        cells
    });
    let Some(headers) = rows.next() else {
        return Ok(CsvOutput {
            doc: Document::new(vec![]),
            warnings,
            rows: 0,
            tables: 0,
        });
    };
    let rows: Vec<_> = rows.collect();
    let n = rows.len();
    Ok(CsvOutput {
        doc: Document::new(vec![Node::Table {
            alignments: Vec::new(),
            headers,
            rows,
            source: None,
        }]),
        warnings,
        rows: n,
        tables: 1,
    })
}

/// Trim surrounding whitespace without reallocating the field.
fn trim_in_place(f: &mut String) {
    let end = f.trim_end().len();
    f.truncate(end);
    let lead = f.len() - f.trim_start().len();
    if lead > 0 {
        f.drain(..lead);
    }
}

fn sniff_delimiter(text: &str) -> char {
    const CANDIDATES: [char; 4] = [',', ';', '\t', '|'];
    let mut counts = [0usize; 4];
    let mut quoted = false;
    let mut seen = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '\n' if !quoted => {
                if seen {
                    break;
                }
            }
            _ if !quoted => {
                if let Some(i) = CANDIDATES.iter().position(|d| *d == c) {
                    counts[i] += 1;
                }
                if !c.is_whitespace() {
                    seen = true;
                }
            }
            _ => {}
        }
    }
    // First maximum wins, so ties prefer `,`.
    let mut best = 0;
    for i in 1..CANDIDATES.len() {
        if counts[i] > counts[best] {
            best = i;
        }
    }
    CANDIDATES[best]
}

/// Byte-scanning reader: delimiters, quotes and LF are ASCII, so runs between
/// them are copied as whole `str` slices instead of char by char.
struct Reader<'a> {
    text: &'a str,
    pos: usize,
    delim: u8,
    max_cols: usize,
    unterminated: bool,
    truncated_cols: bool,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str, delim: char, max_cols: usize) -> Self {
        debug_assert!(delim.is_ascii());
        Self {
            text,
            pos: 0,
            delim: delim as u8,
            max_cols,
            unterminated: false,
            truncated_cols: false,
        }
    }

    /// Next record into `rec` (cleared first); false at end of input. Input is
    /// LF-normalized.
    fn next_record_into(&mut self, rec: &mut Vec<String>) -> bool {
        rec.clear();
        let bytes = self.text.as_bytes();
        if self.pos >= bytes.len() {
            return false;
        }
        let mut field = String::new();
        // Only whitespace so far in this field: a `"` here opens a quoted field.
        let mut at_start = true;
        loop {
            // Unquoted run up to the next delimiter, LF or quote.
            let rest = &bytes[self.pos..];
            let stop = rest
                .iter()
                .position(|&b| b == self.delim || b == b'\n' || b == b'"');
            let run = &self.text[self.pos..self.pos + stop.unwrap_or(rest.len())];
            field.push_str(run);
            if at_start && !run.chars().all(char::is_whitespace) {
                at_start = false;
            }
            let Some(stop) = stop else {
                self.pos = bytes.len();
                self.push_field(rec, &mut field);
                return true;
            };
            self.pos += stop + 1;
            match rest[stop] {
                b'"' if at_start => {
                    field.clear();
                    at_start = false;
                    if !self.quoted(&mut field) {
                        self.unterminated = true;
                        self.push_field(rec, &mut field);
                        return true;
                    }
                }
                b'"' => field.push('"'),
                b'\n' => {
                    self.push_field(rec, &mut field);
                    return true;
                }
                _ => {
                    self.push_field(rec, &mut field);
                    at_start = true;
                }
            }
        }
    }

    /// Body of a quoted field after its opening quote; `""` is a quote.
    /// Returns false when the input ends before the closing quote.
    fn quoted(&mut self, field: &mut String) -> bool {
        let bytes = self.text.as_bytes();
        loop {
            let rest = &bytes[self.pos..];
            let Some(q) = rest.iter().position(|&b| b == b'"') else {
                field.push_str(&self.text[self.pos..]);
                self.pos = bytes.len();
                return false;
            };
            field.push_str(&self.text[self.pos..self.pos + q]);
            self.pos += q + 1;
            if bytes.get(self.pos) == Some(&b'"') {
                field.push('"');
                self.pos += 1;
            } else {
                return true;
            }
        }
    }

    fn push_field(&mut self, rec: &mut Vec<String>, field: &mut String) {
        if rec.len() < self.max_cols {
            rec.push(std::mem::take(field));
        } else {
            self.truncated_cols = true;
            field.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(text: &str, delim: char) -> Vec<Vec<String>> {
        let mut r = Reader::new(text, delim, 100);
        let mut rec = Vec::new();
        std::iter::from_fn(|| r.next_record_into(&mut rec).then(|| rec.clone())).collect()
    }

    #[test]
    fn reader_quotes_and_escapes() {
        assert_eq!(
            records("a,\"b,c\",\"d \"\"q\"\"\"\n\"multi\nline\",x\"y,\n", ','),
            vec![vec!["a", "b,c", "d \"q\""], vec!["multi\nline", "x\"y", ""],]
        );
    }

    #[test]
    fn reader_edge_cases_match_char_semantics() {
        // Leading whitespace before a quote, text after a closing quote, a
        // literal quote mid-field, multibyte text, empty fields and no final LF.
        assert_eq!(
            records("  \"a,b\"x\"y,é\"ü,,\n,\"\"\n\"\"\"\"", ','),
            vec![vec!["a,bx\"y", "é\"ü", "", ""], vec!["", ""], vec!["\""],]
        );
        assert_eq!(records("a;b\tc", ';'), vec![vec!["a", "b\tc"]]);
        assert_eq!(records("", ','), Vec::<Vec<String>>::new());
        assert_eq!(records("\n", ','), vec![vec![""]]);
    }

    #[test]
    fn trim_in_place_keeps_inner_text() {
        for (input, want) in [
            ("  a b ", "a b"),
            ("x", "x"),
            ("   ", ""),
            ("\u{a0}é\t", "é"),
        ] {
            let mut s = input.to_string();
            trim_in_place(&mut s);
            assert_eq!(s, want);
        }
    }

    #[test]
    fn reader_unterminated_quote() {
        let mut r = Reader::new("a,\"open\nrest", ',', 100);
        let mut rec = Vec::new();
        assert!(r.next_record_into(&mut rec));
        assert_eq!(rec, vec!["a", "open\nrest"]);
        assert!(r.unterminated);
        assert!(!r.next_record_into(&mut rec));
    }

    #[test]
    fn delimiter_sniffing() {
        assert_eq!(sniff_delimiter("a;b;c\n1,5;2;3"), ';');
        assert_eq!(sniff_delimiter("\"x;y\",b\n"), ',');
        assert_eq!(sniff_delimiter("a\tb\n"), '\t');
        assert_eq!(sniff_delimiter("a|b|c\n"), '|');
        assert_eq!(sniff_delimiter("\n\nsingle\n"), ',');
    }
}
