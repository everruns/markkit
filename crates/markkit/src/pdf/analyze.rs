//! Deterministic geometry → regions → semantic IR.
//!
//! Decisions: ruling lines take precedence over alignment tables. Borderless
//! tables require repeated row/column alignment plus numeric data or explicit
//! header styling; a page of prose columns is not evidence of a table. A second
//! borderless pass takes columns from vertical gutters (wrapped headers, empty
//! cells) and rejects prose lines and display equations. XY cuts
//! order columns within bands separated by spanning headings/tables. All pair
//! comparisons and grid expansion are bounded before allocating a grid.

use crate::ir::{ListItem, Node, Source, TableCell};
use crate::layout::{PdfBlock, PdfCell, PdfLayout, PdfLine};
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::{Error, MarkkitBuilder, PdfLayoutMode, PdfRtl};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Per-page inputs gathered during interpretation (indexed by page order).
pub(super) struct PageHints<'a> {
    pub rules: &'a [Vec<Rule>],
    pub links: &'a [Vec<super::nav::LinkArea>],
    pub outline: &'a HashMap<usize, Vec<super::nav::OutlineEntry>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Rule {
    pub a: [f64; 2],
    pub b: [f64; 2],
}
pub(super) fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}
fn bbox(points: impl Iterator<Item = [f64; 4]>) -> [f64; 4] {
    points.reduce(union).unwrap_or([0.0; 4])
}
fn cx(b: [f64; 4]) -> f64 {
    (b[0] + b[2]) * 0.5
}
fn cy(b: [f64; 4]) -> f64 {
    (b[1] + b[3]) * 0.5
}
fn inside(b: [f64; 4], x: f64, y: f64) -> bool {
    x >= b[0] - 0.5 && x <= b[2] + 0.5 && y >= b[1] - 0.5 && y <= b[3] + 0.5
}

struct Work<'a> {
    remaining: usize,
    clock: &'a Budget,
}
impl Work<'_> {
    fn tick(&mut self, n: usize) -> Result<(), Error> {
        self.clock.check_time()?;
        self.remaining = self.remaining.checked_sub(n).ok_or_else(|| {
            LimitExceeded::new(
                LimitKind::MaxPdfDecodedSize,
                "PDF geometry analysis exceeds max_pdf_decoded_size work budget",
            )
        })?;
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct Coords(u16);
impl Coords {
    fn point(self, p: [f64; 2]) -> [f64; 2] {
        match self.0 {
            90 => [p[1], -p[0]],
            180 => [-p[0], -p[1]],
            270 => [-p[1], p[0]],
            _ => p,
        }
    }
    fn inverse(self) -> Self {
        Self((360 - self.0) % 360)
    }
    fn rect(self, b: [f64; 4]) -> [f64; 4] {
        bbox(
            [[b[0], b[1]], [b[0], b[3]], [b[2], b[1]], [b[2], b[3]]]
                .into_iter()
                .map(|p| {
                    let [x, y] = self.point(p);
                    [x, y, x, y]
                }),
        )
    }
}
#[derive(Clone, Debug)]
struct Word {
    text: String,
    rect: [f64; 4],
    display: [f64; 4],
    y: f64,
    size: f64,
    span: usize,
    bold: bool,
    italic: bool,
    role: Option<String>,
    link: Option<String>,
    /// OCR engine output: already logical, never reordered.
    ocr: bool,
    /// Right-to-left handling decided for this word's row.
    bidi: Bidi,
    /// Explicit space before this word (reordered text has no usable geometry).
    sep: Option<bool>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bidi {
    Keep,
    /// Logical text layer: expand presentation forms only.
    Logical,
    /// Visual order; `Some(true)` = RTL paragraph, `None` = from the line's
    /// ends. `page`: the page's majority direction for undecided lines.
    Visual {
        base: Option<bool>,
        page: bool,
    },
}
#[derive(Clone, Debug)]
struct Line {
    words: Vec<Word>,
    rect: [f64; 4],
    size: f64,
    y: f64,
    /// Heading level from a matching outline (bookmark) entry.
    outline: Option<u8>,
}
impl Line {
    fn new(words: Vec<Word>) -> Self {
        let rect = bbox(words.iter().map(|w| w.rect));
        let size = words.iter().map(|w| w.size).fold(0.1, f64::max);
        let y = words.first().map_or(0.0, |w| w.y);
        Self {
            words,
            rect,
            size,
            y,
            outline: None,
        }
    }
    fn text(&self) -> String {
        plain(&self.words)
    }
    fn geometry(&self) -> PdfLine {
        PdfLine {
            bbox: bbox(self.words.iter().map(|w| w.display)),
            span_ids: ids(&self.words),
        }
    }
}
fn ids(words: &[Word]) -> Vec<usize> {
    words
        .iter()
        .map(|w| w.span)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
fn plain(words: &[Word]) -> String {
    let words = logical(words);
    let mut s = String::new();
    let mut prev: Option<&Word> = None;
    for w in words.iter() {
        if let Some(p) = prev
            && gap(p, w)
        {
            s.push(' ');
        }
        s.push_str(&w.text);
        prev = Some(w);
    }
    s
}
fn gap(p: &Word, w: &Word) -> bool {
    if let Some(sep) = w.sep {
        return sep;
    }
    new_row(p, w) || w.rect[0] - p.rect[2] > w.size * 0.15
}
fn new_row(p: &Word, w: &Word) -> bool {
    (w.y - p.y).abs() > w.size * 0.4
}
/// Words in logical order: each row of a visual-order slice is reordered on
/// its own (a cell or paragraph never reorders across lines).
fn logical(words: &[Word]) -> Cow<'_, [Word]> {
    if words.iter().all(|w| w.bidi == Bidi::Keep) {
        return Cow::Borrowed(words);
    }
    let mut out = Vec::with_capacity(words.len());
    let mut start = 0;
    while start < words.len() {
        let end = (start + 1..words.len())
            .find(|&i| new_row(&words[i - 1], &words[i]))
            .unwrap_or(words.len());
        let row = &words[start..end];
        let visual = row.iter().find_map(|w| match w.bidi {
            Bidi::Visual { base, page } => Some((base, page)),
            _ => None,
        });
        match visual {
            Some((base, page)) => {
                let texts = row.iter().map(|w| w.text.as_str()).collect::<Vec<_>>();
                let spaces = (0..row.len())
                    .map(|i| i > 0 && gap(&row[i - 1], &row[i]))
                    .collect::<Vec<_>>();
                for (k, p) in super::rtl::reorder(&texts, &spaces, base, page)
                    .into_iter()
                    .enumerate()
                {
                    let mut w = row[p.word].clone();
                    w.text = p.text;
                    // A row's first word still breaks from the previous row on geometry.
                    w.sep = (k > 0).then_some(p.space);
                    out.push(w);
                }
            }
            None => out.extend(row.iter().map(|w| {
                let mut w = w.clone();
                if w.bidi == Bidi::Logical {
                    w.text = super::rtl::expand(&w.text).into_owned();
                }
                w
            })),
        }
        start = end;
    }
    Cow::Owned(out)
}
/// Styled inline nodes; consecutive words under one link annotation become a
/// single `Node::Link` (separating spaces stay outside the link).
fn inline(words: &[Word]) -> Vec<Node> {
    let words = logical(words);
    let words = &words[..];
    let mut nodes = Vec::new();
    let mut start = 0;
    while start < words.len() {
        let link = &words[start].link;
        let end = words[start..]
            .iter()
            .position(|w| &w.link != link)
            .map_or(words.len(), |n| start + n);
        if start > 0 && gap(&words[start - 1], &words[start]) {
            nodes.push(Node::Text(" ".into()));
        }
        let children = styled(&words[start..end]);
        match link {
            Some(url) => nodes.push(Node::Link {
                url: url.clone(),
                title: None,
                children,
            }),
            None => nodes.extend(children),
        }
        start = end;
    }
    nodes
}
/// Join a link split across wrapped lines: `Link(u) " " Link(u)` → one link.
fn merge_links(nodes: &mut Vec<Node>) {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes.drain(..) {
        if let Node::Link { url, children, .. } = &n
            && out.len() >= 2
            && matches!(&out[out.len() - 1], Node::Text(t) if t == " ")
            && matches!(&out[out.len() - 2], Node::Link { url: u, .. } if u == url)
        {
            out.pop();
            if let Some(Node::Link { children: prev, .. }) = out.last_mut() {
                prev.push(Node::Text(" ".into()));
                prev.extend(children.iter().cloned());
            }
            continue;
        }
        out.push(n);
    }
    *nodes = out;
}
fn styled(words: &[Word]) -> Vec<Node> {
    let mut nodes = Vec::new();
    let mut buffer = String::new();
    let mut style = (false, false);
    let mut prev: Option<&Word> = None;
    let flush = |nodes: &mut Vec<Node>, buffer: &mut String, style: (bool, bool)| {
        if buffer.is_empty() {
            return;
        }
        let mut node = Node::Text(std::mem::take(buffer));
        if style.1 {
            node = Node::Italic {
                children: vec![node],
            };
        }
        if style.0 {
            node = Node::Bold {
                children: vec![node],
            };
        }
        nodes.push(node);
    };
    for w in words {
        let gap = prev.is_some_and(|p| gap(p, w));
        if (w.bold, w.italic) != style {
            flush(&mut nodes, &mut buffer, style);
            if gap {
                nodes.push(Node::Text(" ".into()));
            }
            style = (w.bold, w.italic);
        } else if gap {
            buffer.push(' ');
        }
        buffer.push_str(&w.text);
        prev = Some(w);
    }
    flush(&mut nodes, &mut buffer, style);
    nodes
}

fn rows(mut words: Vec<Word>) -> Vec<Line> {
    words.sort_by(|a, b| {
        a.y.total_cmp(&b.y)
            .then(a.rect[0].total_cmp(&b.rect[0]))
            .then(a.span.cmp(&b.span))
    });
    let mut rows: Vec<Line> = Vec::new();
    for w in words {
        if let Some(last) = rows.last_mut()
            && (last.y - w.y).abs() <= 0.4 * last.size.max(w.size)
        {
            last.rect = union(last.rect, w.rect);
            last.size = last.size.max(w.size);
            last.words.push(w);
        } else {
            rows.push(Line::new(vec![w]));
        }
    }
    for row in &mut rows {
        row.words
            .sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]).then(a.span.cmp(&b.span)));
    }
    rows
}
fn fragments(row: Line) -> Vec<Line> {
    let mut out = Vec::new();
    let mut words = Vec::new();
    let mut right = None;
    for w in row.words {
        if right.is_some_and(|r| w.rect[0] - r >= 0.8 * row.size) && !words.is_empty() {
            out.push(Line::new(std::mem::take(&mut words)));
        }
        right = Some(w.rect[2]);
        words.push(w);
    }
    if !words.is_empty() {
        out.push(Line::new(words));
    }
    out
}
#[derive(Clone)]
struct Region {
    rect: [f64; 4],
    lines: Vec<Line>,
    node: Option<Node>,
    cells: Vec<PdfCell>,
    removed: Option<&'static str>,
}
impl Region {
    fn line(line: Line) -> Self {
        Self {
            rect: line.rect,
            lines: vec![line],
            node: None,
            cells: Vec::new(),
            removed: None,
        }
    }
}

/// `(page, lines)` whose right-to-left order had no evidence of its own.
pub(super) type UncertainRtl = Vec<(u32, usize)>;

pub(super) fn analyze(
    layout: &mut PdfLayout,
    hints: &PageHints<'_>,
    cfg: &MarkkitBuilder,
    clock: &Budget,
) -> Result<(Vec<Node>, UncertainRtl), Error> {
    let mut work = Work {
        remaining: cfg.limits.max_pdf_decoded_size,
        clock,
    };
    let repeated = repeated_margins(layout);
    let mut sizes: HashMap<i32, usize> = HashMap::new();
    for p in &layout.pages {
        for s in &p.spans {
            *sizes.entry((s.size * 2.0).round() as i32).or_default() += s.text.chars().count();
        }
    }
    let body = sizes
        .into_iter()
        .max_by_key(|(s, n)| (*n, -*s))
        .map_or(10.0, |(s, _)| f64::from(s) * 0.5);
    let mut heading_sizes = layout
        .pages
        .iter()
        .flat_map(|p| &p.spans)
        .filter(|s| s.size >= body * 1.2 && s.text.chars().count() <= 200)
        .map(|s| (s.size * 2.0).round() as i32)
        .collect::<Vec<_>>();
    heading_sizes.sort_unstable_by(|a, b| b.cmp(a));
    heading_sizes.dedup();
    let mut nodes = Vec::new();
    let mut uncertain = Vec::new();
    for (pi, page) in layout.pages.iter_mut().enumerate() {
        work.tick(1)?;
        let mut angles = HashMap::<u16, usize>::new();
        for s in &page.spans {
            let a = ((s.angle / 90.0).round() as u16 % 4) * 90;
            *angles.entry(a).or_default() += s.text.chars().count();
        }
        let coords = Coords(
            angles
                .into_iter()
                .max_by_key(|(a, n)| (*n, std::cmp::Reverse(*a)))
                .map_or(0, |(a, _)| a),
        );
        let links = hints.links.get(pi).map_or(&[][..], Vec::as_slice);
        let mut titles = hints
            .outline
            .get(&pi)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|e| (e, false))
            .collect::<Vec<_>>();
        let flip = matches!(
            cfg.pdf_rtl,
            PdfRtl::Auto | PdfRtl::VisualRtl | PdfRtl::VisualLtr
        );
        let words = page
            .spans
            .iter()
            .flat_map(|s| {
                s.words.iter().map(move |w| Word {
                    // A word whose glyphs advance leftwards (logical RTL
                    // painting) reads right to left: flip it to visual order.
                    text: if flip
                        && !s.ocr
                        && coords.point(w.baseline[1])[0] < coords.point(w.baseline[0])[0] - 0.01
                        && super::rtl::has_rtl(&w.text)
                    {
                        super::rtl::reverse_clusters(&w.text)
                    } else {
                        w.text.clone()
                    },
                    link: links
                        .iter()
                        .find(|l| l.contains(cx(w.bbox), cy(w.bbox)))
                        .map(|l| l.url.clone()),
                    rect: coords.rect(w.bbox),
                    display: w.bbox,
                    // OCR spans are engine lines: group their words by the
                    // line's start so a skewed line stays one row.
                    y: coords.point(if s.ocr { s.baseline[0] } else { w.baseline[0] })[1],
                    size: s.size.max(0.1),
                    span: s.id,
                    bold: s.bold,
                    italic: s.italic,
                    role: s.role.clone(),
                    ocr: s.ocr,
                    bidi: Bidi::Keep,
                    sep: None,
                })
            })
            .collect::<Vec<_>>();
        let mut page_rows = rows(words);
        let (uncertain_rows, rtl_page) = tag_rtl(&mut page_rows, cfg.pdf_rtl, &mut work)?;
        if uncertain_rows > 0 {
            uncertain.push((page.page, uncertain_rows));
        }
        let mut removed = Vec::new();
        let mut active = Vec::new();
        for row in page_rows {
            let text = margin_key(&row.text());
            let margin = row.words.iter().all(|w| w.display[3] < page.height * 0.08)
                || row.words.iter().all(|w| w.display[1] > page.height * 0.92);
            if cfg.pdf_remove_repeated_headers && margin && repeated.contains(&text) {
                let kind = if cy(row.words[0].display) < page.height * 0.5 {
                    "header"
                } else {
                    "footer"
                };
                let mut r = Region::line(row);
                r.removed = Some(kind);
                removed.push(r);
            } else {
                active.extend(row.words);
            }
        }
        let mut used = vec![false; active.len()];
        let rs = hints
            .rules
            .get(pi)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|r| Rule {
                a: coords.point(r.a),
                b: coords.point(r.b),
            })
            .collect::<Vec<_>>();
        let mode = cfg.pdf_layout_mode;
        let mut regions = if mode == PdfLayoutMode::Raw {
            Vec::new()
        } else {
            ruled_tables(&active, &mut used, &rs, coords, cfg, &mut work)?
        };
        let remaining = active
            .into_iter()
            .enumerate()
            .filter_map(|(i, w)| (!used[i]).then_some(w))
            .collect::<Vec<_>>();
        let mut ordered = Vec::new();
        if mode == PdfLayoutMode::Raw {
            // Whole baselines, top to bottom: no fragments, tables or columns.
            regions.extend(rows(remaining).into_iter().map(Region::line));
            regions.extend(removed);
            work.tick(regions.len())?;
            regions.sort_by(|a, b| {
                a.rect[1]
                    .total_cmp(&b.rect[1])
                    .then(a.rect[0].total_cmp(&b.rect[0]))
            });
            ordered.extend(regions.into_iter().map(Some));
        } else {
            let mut line_rows = rows(remaining)
                .into_iter()
                .map(fragments)
                .collect::<Vec<_>>();
            if mode != PdfLayoutMode::Columns {
                let loose = mode == PdfLayoutMode::Tables;
                regions.extend(borderless_tables(
                    &mut line_rows,
                    coords,
                    loose,
                    cfg,
                    &mut work,
                )?);
                regions.extend(gutter_tables(
                    &mut line_rows,
                    coords,
                    loose,
                    cfg,
                    &mut work,
                )?);
            }
            regions.extend(line_rows.into_iter().flatten().map(Region::line));
            regions.extend(removed);
            order(regions, body, 0, rtl_page, &mut ordered, &mut work)?;
        }
        let mut paras: Vec<Region> = Vec::new();
        let mut force = true;
        for atom in ordered {
            let Some(mut r) = atom else {
                force = true;
                continue;
            };
            if r.node.is_some() || r.removed.is_some() {
                paras.push(r);
                force = true;
                continue;
            }
            let text = r.lines[0].text();
            if !titles.is_empty() {
                let key = super::nav::title_key(&text);
                if let Some((e, used)) = titles.iter_mut().find(|(e, u)| !*u && e.key == key) {
                    *used = true;
                    r.lines[0].outline = Some(e.level);
                }
            }
            let line = &r.lines[0];
            let item = list_prefix(&text).is_some();
            let heading = is_heading(line, body);
            let join = !force
                && !item
                && !heading
                && paras.last().is_some_and(|p| {
                    p.node.is_none()
                        && p.removed.is_none()
                        && p.lines.last().is_some_and(|prev| {
                            let d = line.y - prev.y;
                            d > 0.0
                                && d <= 1.7 * line.size.max(prev.size)
                                && (prev.size - line.size).abs() < 0.15 * prev.size.max(line.size)
                                && !is_heading(prev, body)
                        })
                });
            if join {
                let last = paras.last_mut().unwrap();
                last.rect = union(last.rect, r.rect);
                last.lines.append(&mut r.lines);
            } else {
                paras.push(r);
            }
            force = false;
        }
        page.blocks.clear();
        for r in paras {
            work.tick(1)?;
            clock.add_nodes(1)?;
            let all = r
                .lines
                .iter()
                .flat_map(|l| l.words.iter().cloned())
                .collect::<Vec<_>>();
            let mut block = PdfBlock {
                id: page.blocks.len(),
                kind: r.removed.unwrap_or("paragraph").into(),
                bbox: bbox(all.iter().map(|w| w.display)),
                span_ids: ids(&all),
                lines: r.lines.iter().map(Line::geometry).collect(),
                cells: r.cells,
            };
            if !block.cells.is_empty() {
                block.bbox = bbox(block.cells.iter().map(|c| c.bbox));
            }
            if r.removed.is_some() {
                page.blocks.push(block);
                continue;
            }
            let mut node = if let Some(n) = r.node {
                block.kind = "table".into();
                n
            } else {
                let mut children = Vec::new();
                let mut text = String::new();
                for l in &r.lines {
                    let value = l.text();
                    if !children.is_empty() {
                        if text.ends_with('-')
                            && value.chars().next().is_some_and(char::is_lowercase)
                        {
                            trim_hyphen(&mut children);
                        } else {
                            children.push(Node::Text(" ".into()));
                        }
                    }
                    children.extend(inline(&l.words));
                    text.push_str(&value);
                }
                merge_links(&mut children);
                if let Some((ordered, start, len)) = list_prefix(&text) {
                    block.kind = "list".into();
                    remove_prefix(&mut children, len);
                    Node::List {
                        ordered,
                        start,
                        items: vec![ListItem::new(vec![Node::paragraph(children)])],
                        source: None,
                    }
                } else if is_heading(&r.lines[0], body) {
                    block.kind = "heading".into();
                    let level = r.lines[0]
                        .words
                        .iter()
                        .find_map(|w| {
                            w.role
                                .as_deref()
                                .and_then(|r| r.strip_prefix('H'))
                                .and_then(|n| n.parse::<u8>().ok())
                        })
                        .or(r.lines[0].outline)
                        .unwrap_or_else(|| {
                            (heading_sizes
                                .iter()
                                .position(|s| *s == (r.lines[0].size * 2.0).round() as i32)
                                .unwrap_or(0)
                                + 1)
                            .min(6) as u8
                        });
                    Node::heading(level, children)
                } else {
                    Node::paragraph(children)
                }
            };
            if cfg.track_sources || cfg.pdf_layout || cfg.split_pages {
                let mut source = Source::default().with_page(page.page);
                source.layout_block = cfg.pdf_layout.then_some(block.id);
                node.set_source(source);
            }
            // Adjacent list items share one semantic/layout block, never across pages.
            let merge = match (nodes.last(), &node) {
                (
                    Some(Node::List {
                        ordered: a,
                        start,
                        items,
                        ..
                    }),
                    Node::List {
                        ordered: b,
                        start: next,
                        ..
                    },
                ) => {
                    a == b
                        && (!a || next == &Some(start.unwrap_or(1) + items.len() as u64))
                        && page.blocks.last().is_some_and(|b| b.kind == "list")
                }
                _ => false,
            };
            if merge {
                if let (Some(Node::List { items, .. }), Node::List { items: more, .. }) =
                    (nodes.last_mut(), node)
                {
                    items.extend(more);
                }
                let prev = page.blocks.last_mut().unwrap();
                prev.bbox = union(prev.bbox, block.bbox);
                prev.lines.extend(block.lines);
                prev.span_ids.extend(block.span_ids);
                prev.span_ids.sort_unstable();
                prev.span_ids.dedup();
            } else {
                nodes.push(node);
                page.blocks.push(block);
            }
        }
    }
    // Account for retained block/cell metadata before it is returned. Word/source
    // text is separately bounded during interpretation; this checks added geometry.
    let extra = layout
        .pages
        .iter()
        .flat_map(|p| &p.blocks)
        .try_fold(0usize, |n, b| {
            n.checked_add(
                std::mem::size_of::<PdfBlock>()
                    + b.span_ids.len() * std::mem::size_of::<usize>()
                    + b.lines
                        .iter()
                        .map(|l| {
                            std::mem::size_of::<PdfLine>()
                                + l.span_ids.len() * std::mem::size_of::<usize>()
                        })
                        .sum::<usize>()
                    + b.cells
                        .iter()
                        .map(|c| {
                            std::mem::size_of::<PdfCell>()
                                + c.span_ids.len() * std::mem::size_of::<usize>()
                        })
                        .sum::<usize>(),
            )
        });
    if extra.is_none_or(|n| n > cfg.limits.max_pdf_decoded_size) {
        return Err(LimitExceeded::new(
            LimitKind::MaxPdfDecodedSize,
            "PDF region geometry exceeds max_pdf_decoded_size",
        )
        .into());
    }
    Ok((nodes, uncertain))
}

/// Decide right-to-left order per row (see `rtl.rs`). Returns the rows decided
/// without their own evidence and whether RTL is the page's majority script.
fn tag_rtl(rows: &mut [Line], mode: PdfRtl, work: &mut Work<'_>) -> Result<(usize, bool), Error> {
    use super::rtl;
    let (mut strong_r, mut strong_l) = (0usize, 0usize);
    let mut candidates = Vec::new();
    let mut page = rtl::Votes::default();
    for (i, row) in rows.iter().enumerate() {
        if !row.words.iter().any(|w| rtl::has_rtl(&w.text)) {
            strong_l += row.words.iter().map(|w| w.text.len()).sum::<usize>();
            continue;
        }
        let text = plain(&row.words);
        work.tick(text.len())?;
        for c in text.chars() {
            match rtl::class(c) {
                rtl::Class::R => strong_r += 1,
                rtl::Class::L => strong_l += 1,
                _ => {}
            }
        }
        if mode == PdfRtl::Preserve || row.words.iter().all(|w| w.ocr) {
            continue;
        }
        let votes = if mode == PdfRtl::Auto {
            rtl::evidence(&text)
        } else {
            rtl::Votes::default()
        };
        page.add(votes);
        let blocked = text.len() > rtl::MAX_LINE_BYTES || rtl::has_controls(&text);
        candidates.push((i, votes, blocked));
    }
    let mut uncertain = 0;
    let rtl_page = strong_r > strong_l;
    for (i, votes, blocked) in candidates {
        let bidi = match mode {
            _ if blocked => {
                uncertain += 1;
                Bidi::Logical
            }
            PdfRtl::Logical => Bidi::Logical,
            PdfRtl::VisualRtl => Bidi::Visual {
                base: Some(true),
                page: true,
            },
            PdfRtl::VisualLtr => Bidi::Visual {
                base: Some(false),
                page: false,
            },
            _ => {
                // No evidence of its own: follow the page when two or more
                // votes separate its orders, else flag (visual if no evidence).
                let visual = votes.decide().unwrap_or_else(|| {
                    if page.visual.abs_diff(page.logical) < 2 {
                        uncertain += 1;
                    }
                    page.decide().unwrap_or(true)
                });
                if visual {
                    Bidi::Visual {
                        base: None,
                        page: rtl_page,
                    }
                } else {
                    Bidi::Logical
                }
            }
        };
        for w in rows[i].words.iter_mut().filter(|w| !w.ocr) {
            w.bidi = bidi;
        }
    }
    Ok((uncertain, rtl_page))
}
fn is_heading(l: &Line, body: f64) -> bool {
    l.outline.is_some()
        || l.words.iter().any(|w| {
            w.role
                .as_deref()
                .is_some_and(|r| matches!(r, "H1" | "H2" | "H3" | "H4" | "H5" | "H6"))
        })
        || (l.size >= body * 1.2 && l.text().chars().count() <= 200)
}
fn trim_hyphen(nodes: &mut [Node]) {
    if let Some(n) = nodes.last_mut() {
        match n {
            Node::Text(s) => {
                if s.ends_with('-') {
                    s.pop();
                }
            }
            Node::Bold { children } | Node::Italic { children } | Node::Link { children, .. } => {
                trim_hyphen(children)
            }
            _ => {}
        }
    }
}
fn remove_prefix(nodes: &mut Vec<Node>, mut bytes: usize) {
    while bytes > 0 && !nodes.is_empty() {
        if let Node::Text(s) = &mut nodes[0] {
            if s.len() <= bytes {
                bytes -= s.len();
                nodes.remove(0);
            } else {
                s.drain(..bytes);
                bytes = 0;
            }
        } else {
            break;
        }
    }
}
fn list_prefix(s: &str) -> Option<(bool, Option<u64>, usize)> {
    if let Some(c) = s.chars().next()
        && super::BULLETS.contains(&c)
        && s[c.len_utf8()..].starts_with(' ')
    {
        return Some((false, None, c.len_utf8() + 1));
    }
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=10).contains(&n) && s.get(n..n + 2).is_some_and(|x| x == ". " || x == ") ") {
        return Some((true, s[..n].parse().ok(), n + 2));
    }
    None
}
fn margin_key(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_digit() {
                '#'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}
fn repeated_margins(layout: &PdfLayout) -> HashSet<String> {
    let mut counts = HashMap::<String, usize>::new();
    for p in &layout.pages {
        let mut seen = HashSet::new();
        for s in &p.spans {
            if s.bbox[3] < p.height * 0.08 || s.bbox[1] > p.height * 0.92 {
                seen.insert(margin_key(&s.text));
            }
        }
        for key in seen {
            *counts.entry(key).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .filter_map(|(k, n)| (n >= 2 && n * 5 >= layout.pages.len() * 3).then_some(k))
        .collect()
}

// A bounded union-find serves both connected ruling components and merged cells.
struct Sets(Vec<usize>);
impl Sets {
    fn new(n: usize) -> Self {
        Self((0..n).collect())
    }
    fn root(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }
    fn join(&mut self, a: usize, b: usize) {
        let a = self.root(a);
        let b = self.root(b);
        self.0[b] = a;
    }
}
#[derive(Clone, Copy)]
struct Seg {
    vertical: bool,
    pos: f64,
    lo: f64,
    hi: f64,
}
fn segment(r: Rule) -> Option<Seg> {
    if (r.a[0] - r.b[0]).abs() < 0.75 && (r.a[1] - r.b[1]).abs() > 3.0 {
        Some(Seg {
            vertical: true,
            pos: (r.a[0] + r.b[0]) * 0.5,
            lo: r.a[1].min(r.b[1]),
            hi: r.a[1].max(r.b[1]),
        })
    } else if (r.a[1] - r.b[1]).abs() < 0.75 && (r.a[0] - r.b[0]).abs() > 3.0 {
        Some(Seg {
            vertical: false,
            pos: (r.a[1] + r.b[1]) * 0.5,
            lo: r.a[0].min(r.b[0]),
            hi: r.a[0].max(r.b[0]),
        })
    } else {
        None
    }
}
fn unique(mut vals: Vec<f64>) -> Vec<f64> {
    vals.sort_by(f64::total_cmp);
    vals.dedup_by(|a, b| (*a - *b).abs() < 0.75);
    vals
}
fn covers(
    segs: &[Seg],
    vertical: bool,
    pos: f64,
    lo: f64,
    hi: f64,
    work: &mut Work<'_>,
) -> Result<bool, Error> {
    let mut parts = Vec::new();
    for s in segs {
        work.tick(1)?;
        if s.vertical == vertical && (s.pos - pos).abs() < 0.75 && s.hi >= lo && s.lo <= hi {
            parts.push((s.lo, s.hi));
        }
    }
    parts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut end = lo;
    for (a, b) in parts {
        if a > end + 0.75 {
            return Ok(false);
        }
        end = end.max(b);
    }
    Ok(end >= hi - 0.75)
}
fn grid_limit(rows: usize, cols: usize, cfg: &MarkkitBuilder) -> Result<(), Error> {
    if rows > cfg.limits.max_sheet_rows
        || cols > cfg.limits.max_sheet_cols
        || rows
            .checked_mul(cols)
            .is_none_or(|n| n as u64 > cfg.limits.max_spreadsheet_cells)
    {
        Err(LimitExceeded::new(
            LimitKind::MaxSpreadsheetCells,
            "PDF table exceeds row/column/grid limits",
        )
        .into())
    } else {
        Ok(())
    }
}
fn ruled_tables(
    words: &[Word],
    used: &mut [bool],
    rules: &[Rule],
    coords: Coords,
    cfg: &MarkkitBuilder,
    work: &mut Work<'_>,
) -> Result<Vec<Region>, Error> {
    let segs = rules.iter().filter_map(|r| segment(*r)).collect::<Vec<_>>();
    let mut sets = Sets::new(segs.len());
    for (i, a) in segs.iter().enumerate() {
        for (j, b) in segs[..i].iter().enumerate() {
            work.tick(1)?;
            let touch = if a.vertical == b.vertical {
                (a.pos - b.pos).abs() < 0.75 && a.lo <= b.hi + 0.75 && b.lo <= a.hi + 0.75
            } else {
                let (v, h) = if a.vertical { (a, b) } else { (b, a) };
                v.pos >= h.lo - 0.75
                    && v.pos <= h.hi + 0.75
                    && h.pos >= v.lo - 0.75
                    && h.pos <= v.hi + 0.75
            };
            if touch {
                sets.join(i, j);
            }
        }
    }
    let mut groups = BTreeMap::<usize, Vec<Seg>>::new();
    for (i, s) in segs.into_iter().enumerate() {
        groups.entry(sets.root(i)).or_default().push(s);
    }
    let mut out = Vec::new();
    for segs in groups.into_values() {
        let xs = unique(segs.iter().filter(|s| s.vertical).map(|s| s.pos).collect());
        let ys = unique(segs.iter().filter(|s| !s.vertical).map(|s| s.pos).collect());
        if xs.len() < 3 || ys.len() < 3 {
            continue;
        }
        let (nr, nc) = (ys.len() - 1, xs.len() - 1);
        grid_limit(nr, nc, cfg)?;
        work.clock.add_nodes(nr * nc)?;
        let bounds = [xs[0], ys[0], *xs.last().unwrap(), *ys.last().unwrap()];
        if words
            .iter()
            .enumerate()
            .filter(|(i, w)| !used[*i] && inside(bounds, cx(w.rect), cy(w.rect)))
            .count()
            < 2
        {
            continue;
        }
        let mut cells = Sets::new(nr * nc);
        for r in 0..nr {
            for c in 0..nc {
                if c + 1 < nc && !covers(&segs, true, xs[c + 1], ys[r], ys[r + 1], work)? {
                    cells.join(r * nc + c, r * nc + c + 1);
                }
                if r + 1 < nr && !covers(&segs, false, ys[r + 1], xs[c], xs[c + 1], work)? {
                    cells.join(r * nc + c, (r + 1) * nc + c);
                }
            }
        }
        let mut groups = BTreeMap::<usize, Vec<(usize, usize)>>::new();
        for r in 0..nr {
            for c in 0..nc {
                groups
                    .entry(cells.root(r * nc + c))
                    .or_default()
                    .push((r, c));
            }
        }
        if groups.values().any(|slots| {
            let r0 = slots.iter().map(|x| x.0).min().unwrap();
            let r1 = slots.iter().map(|x| x.0).max().unwrap();
            let c0 = slots.iter().map(|x| x.1).min().unwrap();
            let c1 = slots.iter().map(|x| x.1).max().unwrap();
            (r1 - r0 + 1) * (c1 - c0 + 1) != slots.len()
        }) {
            continue;
        }
        let mut assigned = BTreeMap::<usize, Vec<Word>>::new();
        let mut selected = Vec::new();
        for (i, w) in words.iter().enumerate() {
            work.tick(1)?;
            if !used[i] && inside(bounds, cx(w.rect), cy(w.rect)) {
                let c = xs
                    .partition_point(|x| *x <= cx(w.rect))
                    .saturating_sub(1)
                    .min(nc - 1);
                let r = ys
                    .partition_point(|y| *y <= cy(w.rect))
                    .saturating_sub(1)
                    .min(nr - 1);
                assigned
                    .entry(cells.root(r * nc + c))
                    .or_default()
                    .push(w.clone());
                selected.push(i);
            }
        }
        // Bands holding several unruled data rows (rules every few rows):
        // split them where every cell has the same aligned lines.
        let lines_of = |root: usize, assigned: &BTreeMap<usize, Vec<Word>>| {
            rows(assigned.get(&root).cloned().unwrap_or_default())
        };
        let mut split = vec![0usize; nr];
        for (r, k) in split.iter_mut().enumerate() {
            let roots = (0..nc).map(|c| cells.root(r * nc + c)).collect::<Vec<_>>();
            let single = roots
                .iter()
                .all(|&root| (0..nr * nc).filter(|&i| cells.root(i) == root).count() == 1);
            if !single {
                continue;
            }
            let per = roots
                .iter()
                .map(|&root| lines_of(root, &assigned))
                .collect::<Vec<_>>();
            let n = per.iter().map(Vec::len).max().unwrap_or(0);
            let aligned = n >= 2
                && per.iter().filter(|l| !l.is_empty()).count() >= 2
                && per.iter().all(|l| {
                    l.is_empty()
                        || (l.len() == n
                            && l.iter().zip(&per[0]).all(|(a, b)| {
                                per[0].len() != n || (a.y - b.y).abs() <= 0.4 * a.size
                            }))
                });
            let numbers = per.iter().flatten().filter(|l| numeric(&l.text())).count();
            if aligned && numbers * 2 >= per.iter().flatten().count() {
                *k = n;
            }
        }
        let offset = split
            .iter()
            .scan(0, |acc, &k| {
                let o = *acc;
                *acc += k.max(1);
                Some(o)
            })
            .collect::<Vec<_>>();
        let total = offset.last().map_or(0, |o| o + split[nr - 1].max(1));
        grid_limit(total, nc, cfg)?;
        let mut geometry = Vec::new();
        let mut table_rows = vec![Vec::new(); total];
        let mut all = Vec::new();
        let mut ordered = groups
            .into_iter()
            .map(|(root, slots)| {
                let r0 = slots.iter().map(|x| x.0).min().unwrap();
                let r1 = slots.iter().map(|x| x.0).max().unwrap();
                let c0 = slots.iter().map(|x| x.1).min().unwrap();
                let c1 = slots.iter().map(|x| x.1).max().unwrap();
                (r0, c0, r1, c1, root)
            })
            .collect::<Vec<_>>();
        ordered.sort_unstable();
        for (r, c, r1, c1, root) in ordered {
            if split[r] >= 2 {
                let parts = rows(assigned.remove(&root).unwrap_or_default());
                for k in 0..split[r] {
                    let ws = parts.get(k).map(|l| l.words.clone()).unwrap_or_default();
                    table_rows[offset[r] + k].push(TableCell::new(inline(&ws)));
                    let rect = if ws.is_empty() {
                        [xs[c], ys[r], xs[c + 1], ys[r + 1]]
                    } else {
                        bbox(ws.iter().map(|w| w.rect))
                    };
                    geometry.push(PdfCell {
                        row: offset[r] + k,
                        column: c,
                        rowspan: 1,
                        colspan: 1,
                        bbox: coords.inverse().rect(rect),
                        span_ids: ids(&ws),
                    });
                    all.extend(ws);
                }
                continue;
            }
            let (gr, gr1) = (r, r1);
            let r = offset[gr];
            let r1 = offset[gr1] + split[gr1].max(1) - 1;
            let mut ws = assigned.remove(&root).unwrap_or_default();
            ws.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.rect[0].total_cmp(&b.rect[0])));
            let cs = (c1 - c + 1) as u32;
            let rs = (r1 - r + 1) as u32;
            table_rows[r].push(TableCell::new(inline(&ws)).with_span(cs, rs));
            geometry.push(PdfCell {
                row: r,
                column: c,
                rowspan: rs,
                colspan: cs,
                bbox: coords
                    .inverse()
                    .rect([xs[c], ys[gr], xs[c1 + 1], ys[gr1 + 1]]),
                span_ids: ids(&ws),
            });
            all.extend(ws);
        }
        for i in selected {
            used[i] = true;
        }
        let headers = table_rows.remove(0);
        out.push(Region {
            rect: bounds,
            lines: rows(all),
            node: Some(Node::Table {
                alignments: Vec::new(),
                headers,
                rows: table_rows,
                source: None,
            }),
            cells: geometry,
            removed: None,
        });
    }
    Ok(out)
}
fn numeric(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_digit() || c.is_whitespace() || ".,%$€£¥+-−()/:".contains(c))
}
/// `loose` (`PdfLayoutMode::Tables`) accepts aligned rows without numeric
/// data or header styling.
fn borderless_tables(
    rows: &mut [Vec<Line>],
    coords: Coords,
    loose: bool,
    cfg: &MarkkitBuilder,
    work: &mut Work<'_>,
) -> Result<Vec<Region>, Error> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        work.tick(1)?;
        let cols = rows[i].len();
        if cols < 2 {
            i += 1;
            continue;
        }
        let anchors = rows[i].iter().map(|l| l.rect).collect::<Vec<_>>();
        let size = rows[i][0].size;
        let mut logical = vec![rows[i].iter().cloned().map(|l| vec![l]).collect::<Vec<_>>()];
        let mut end = i + 1;
        while end < rows.len() && !rows[end].is_empty() {
            work.tick(1)?;
            let gap = rows[end][0].y - rows[end - 1][0].y;
            if gap > 3.0 * size {
                break;
            }
            if rows[end].len() == cols
                && rows[end].iter().zip(&anchors).all(|(l, a)| {
                    (l.rect[0] - a[0]).abs() <= 2.0 * size || (l.rect[2] - a[2]).abs() <= 2.0 * size
                })
            {
                logical.push(rows[end].iter().cloned().map(|l| vec![l]).collect());
            } else if logical.len() > 1
                && rows[end].len() == 1
                && gap < 1.7 * size
                && (rows[end][0].rect[0] - anchors[0][0]).abs() < size
                && !numeric(&rows[end][0].text())
            {
                logical.last_mut().unwrap()[0].push(rows[end][0].clone());
            } else {
                break;
            }
            end += 1;
        }
        let n = logical.len();
        let compact = logical
            .iter()
            .flat_map(|r| r.iter())
            .flatten()
            .all(|l| l.words.len() <= 5);
        let data = n >= 3
            && (0..cols).any(|c| {
                logical[1..]
                    .iter()
                    .filter(|r| numeric(&r[c].iter().map(Line::text).collect::<Vec<_>>().join(" ")))
                    .count()
                    * 2
                    >= n - 1
            });
        let explicit = rows[i].iter().any(|l| {
            l.words
                .iter()
                .any(|w| w.bold || w.role.as_deref() == Some("TH"))
        });
        if n < 3 || !compact || (!data && !explicit && !loose) {
            i += 1;
            continue;
        }
        grid_limit(n, cols, cfg)?;
        work.clock.add_nodes(n * cols)?;
        let mut geometry = Vec::new();
        let mut table_rows = Vec::new();
        let mut lines = Vec::new();
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for (r, row) in logical.into_iter().enumerate() {
            let mut cells = Vec::new();
            for (c, cell_lines) in row.into_iter().enumerate() {
                let ws = cell_lines
                    .iter()
                    .flat_map(|l| l.words.iter().cloned())
                    .collect::<Vec<_>>();
                let rect = bbox(ws.iter().map(|w| w.rect));
                bounds = union(bounds, rect);
                cells.push(TableCell::new(inline(&ws)));
                geometry.push(PdfCell {
                    row: r,
                    column: c,
                    rowspan: 1,
                    colspan: 1,
                    bbox: coords.inverse().rect(rect),
                    span_ids: ids(&ws),
                });
                lines.extend(cell_lines);
            }
            table_rows.push(cells);
        }
        for row in &mut rows[i..end] {
            row.clear();
        }
        let headers = table_rows.remove(0);
        out.push(Region {
            rect: bounds,
            lines,
            node: Some(Node::Table {
                headers,
                rows: table_rows,
                alignments: Vec::new(),
                source: None,
            }),
            cells: geometry,
            removed: None,
        });
        i = end;
    }
    Ok(out)
}

/// Most columns a gutter table may infer; wider layouts are not tables.
const MAX_GUTTER_COLUMNS: usize = 32;

/// Columns of a block: union of the x-extents of the fragments in its widest
/// rows (the fragment count most rows share, or more), merged where they
/// overlap. Gaps between the merged intervals are the gutters.
fn gutter_columns(block: &[Vec<Line>], size: f64) -> Vec<[f64; 2]> {
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    for r in block.iter().filter(|r| r.len() >= 2) {
        *counts.entry(r.len()).or_default() += 1;
    }
    let Some(mode) = counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
        .map(|(k, _)| *k)
    else {
        return Vec::new();
    };
    let mut spans = block
        .iter()
        .filter(|r| r.len() >= mode)
        .flatten()
        .map(|l| [l.rect[0], l.rect[2]])
        .collect::<Vec<_>>();
    spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut cols: Vec<[f64; 2]> = Vec::new();
    for s in spans {
        match cols.last_mut() {
            Some(c) if s[0] <= c[1] + 0.3 * size => c[1] = c[1].max(s[1]),
            _ => cols.push(s),
        }
    }
    cols
}

/// Math-like cell text: operators, Greek letters, or one lone lowercase
/// letter (a variable; `A`/`B` row labels are common in tables).
fn mathy(t: &str) -> bool {
    let t = t.trim();
    let mut chars = t.chars();
    let lone = matches!((chars.next(), chars.next()), (Some(c), None) if c.is_lowercase());
    lone || t
        .chars()
        .any(|c| "=≤≥∈∉⊂⊆⊗⊕√∑∏∫∞≈≠±∂∇‖→↦".contains(c) || ('\u{0391}'..='\u{03C9}').contains(&c))
}

/// Columns a fragment overlaps (by more than a sliver).
fn overlapped(cols: &[[f64; 2]], rect: [f64; 4], size: f64) -> Vec<usize> {
    cols.iter()
        .enumerate()
        .filter(|(_, c)| rect[2].min(c[1]) - rect[0].max(c[0]) > 0.2 * size)
        .map(|(i, _)| i)
        .collect()
}

/// Column for a fragment: the one it overlaps most, else the nearest.
fn column_of(cols: &[[f64; 2]], rect: [f64; 4]) -> usize {
    let score = |c: &[f64; 2]| {
        let overlap = rect[2].min(c[1]) - rect[0].max(c[0]);
        if overlap > 0.0 {
            overlap
        } else {
            overlap.min(0.0) - (cx(rect) - (c[0] + c[1]) * 0.5).abs()
        }
    };
    cols.iter()
        .enumerate()
        .max_by(|a, b| score(a.1).total_cmp(&score(b.1)))
        .map_or(0, |(i, _)| i)
}

/// Borderless tables whose rows do not all have one fragment per column:
/// wrapped multi-line header cells, empty cells, spanning group headers. The
/// columns come from the vertical gutters of the block's widest rows; rows
/// before the first data row merge into one header row. Evidence required: at
/// least three rows, two data rows (a numeric cell outside the first column)
/// making up a third of the rows, and short cells, so prose columns (long
/// lines, no numbers) never qualify.
/// `loose` (`PdfLayoutMode::Tables`) drops the numeric data-row requirement.
fn gutter_tables(
    rows: &mut [Vec<Line>],
    coords: Coords,
    loose: bool,
    cfg: &MarkkitBuilder,
    work: &mut Work<'_>,
) -> Result<Vec<Region>, Error> {
    // A long non-numeric fragment is a prose line (say, the other column of a
    // two-column page beside the table): it takes no part in the table.
    let cell_like = |l: &Line| l.words.len() < 8 || numeric(&l.text());
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        work.tick(1)?;
        let view = |k: usize| {
            rows[k]
                .iter()
                .filter(|l| cell_like(l))
                .cloned()
                .collect::<Vec<_>>()
        };
        if view(i).len() < 2 {
            i += 1;
            continue;
        }
        let size = view(i).iter().map(|l| l.size).fold(0.1, f64::max);
        let mut end = i + 1;
        let mut singles = 0;
        while end < rows.len() && !rows[end].is_empty() {
            work.tick(1)?;
            if rows[end][0].y - rows[end - 1][0].y > 2.5 * size {
                break;
            }
            match view(end).len() {
                0 => break,
                1 => {
                    singles += 1;
                    if singles > 3 {
                        break;
                    }
                }
                _ => singles = 0,
            }
            end += 1;
        }
        let mut block = (i..end).map(view).collect::<Vec<_>>();
        while block.len() > 1 && block.last().is_some_and(|r| r.len() < 2) {
            block.pop();
        }
        // A single fragment that straddles a gutter is prose or a caption:
        // the table ends before it.
        let mut cols = gutter_columns(&block, size);
        for _ in 0..4 {
            work.tick(block.len())?;
            let Some(k) = (1..block.len()).find(|&k| {
                block[k].len() == 1 && overlapped(&cols, block[k][0].rect, size).len() > 1
            }) else {
                break;
            };
            block.truncate(k);
            while block.len() > 1 && block.last().is_some_and(|r| r.len() < 2) {
                block.pop();
            }
            cols = gutter_columns(&block, size);
        }
        let end = i + block.len();
        let ncols = cols.len();
        if !(2..=MAX_GUTTER_COLUMNS).contains(&ncols) {
            i += 1;
            continue;
        }
        // Leading wrapped header lines that sit inside one column.
        let mut start = i;
        while start > 0 && start + 3 > i {
            let prev = view(start - 1);
            let first = if start == i { &block[0] } else { &rows[start] };
            if prev.len() == 1
                && rows[start - 1].len() == 1
                && first[0].y - prev[0].y <= 1.7 * size
                && overlapped(&cols, prev[0].rect, size).len() == 1
                && prev[0].size <= size * 1.05
            {
                block.insert(0, prev);
                start -= 1;
            } else {
                break;
            }
        }
        let mut grid: Vec<Vec<Vec<Line>>> = Vec::with_capacity(block.len());
        for row in &block {
            let mut cells = vec![Vec::new(); ncols];
            for l in row {
                cells[column_of(&cols, l.rect)].push(l.clone());
            }
            grid.push(cells);
        }
        let text = |cell: &[Line]| cell.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        let is_data = |r: &Vec<Vec<Line>>| r[1..].iter().any(|c| numeric(&text(c)));
        let data_rows = grid.iter().filter(|r| is_data(r)).count();
        let mut cell_words = grid
            .iter()
            .flatten()
            .filter(|c| !c.is_empty())
            .map(|c| c.iter().map(|l| l.words.len()).sum::<usize>())
            .collect::<Vec<_>>();
        cell_words.sort_unstable();
        let median = cell_words.get(cell_words.len() / 2).copied().unwrap_or(0);
        let short = median <= 4 && cell_words.last().is_some_and(|&m| m <= 16);
        if grid.len() < 3 || (!loose && (data_rows < 2 || data_rows * 3 < grid.len())) || !short {
            i += 1;
            continue;
        }
        // Header: everything before the first data row, merged per column.
        let first = grid.iter().position(is_data).unwrap_or(0);
        let mut logical: Vec<Vec<Vec<Line>>> = Vec::new();
        if first > 0 {
            let mut header = vec![Vec::new(); ncols];
            for r in &grid[..first] {
                for (c, cell) in r.iter().enumerate() {
                    header[c].extend(cell.iter().cloned());
                }
            }
            logical.push(header);
        }
        logical.extend(grid.into_iter().skip(first));
        let n = logical.len();
        // Display equations split into aligned fragments too: they leave most
        // of the grid empty and their cells are symbols and single letters.
        let filled = logical.iter().flatten().filter(|c| !c.is_empty()).count();
        let mathy = logical
            .iter()
            .flatten()
            .map(|c| text(c))
            .filter(|t| !numeric(t) && mathy(t))
            .count();
        let tiny = logical
            .iter()
            .flatten()
            .filter(|c| !c.is_empty())
            .filter(|c| text(c).chars().filter(|ch| !ch.is_whitespace()).count() <= 2)
            .count();
        if filled * 5 < n * ncols * 2 || mathy * 4 > filled || (mathy > 0 && tiny * 2 > filled) {
            i += 1;
            continue;
        }
        grid_limit(n, ncols, cfg)?;
        work.clock.add_nodes(n * ncols)?;
        let mut geometry = Vec::new();
        let mut table_rows = Vec::new();
        let mut lines = Vec::new();
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for (r, row) in logical.into_iter().enumerate() {
            let mut cells = Vec::new();
            for (c, cell_lines) in row.into_iter().enumerate() {
                let ws = cell_lines
                    .iter()
                    .flat_map(|l| l.words.iter().cloned())
                    .collect::<Vec<_>>();
                if !ws.is_empty() {
                    let rect = bbox(ws.iter().map(|w| w.rect));
                    bounds = union(bounds, rect);
                    geometry.push(PdfCell {
                        row: r,
                        column: c,
                        rowspan: 1,
                        colspan: 1,
                        bbox: coords.inverse().rect(rect),
                        span_ids: ids(&ws),
                    });
                }
                cells.push(TableCell::new(inline(&ws)));
                lines.extend(cell_lines);
            }
            table_rows.push(cells);
        }
        for row in &mut rows[start..end] {
            row.retain(|l| !cell_like(l));
        }
        let headers = table_rows.remove(0);
        out.push(Region {
            rect: bounds,
            lines,
            node: Some(Node::Table {
                headers,
                rows: table_rows,
                alignments: Vec::new(),
                source: None,
            }),
            cells: geometry,
            removed: None,
        });
        i = end;
    }
    Ok(out)
}

/// XY-cut reading order; `rtl` pages read the right column first.
fn order(
    mut regions: Vec<Region>,
    body: f64,
    depth: usize,
    rtl: bool,
    out: &mut Vec<Option<Region>>,
    work: &mut Work<'_>,
) -> Result<(), Error> {
    if regions.is_empty() {
        return Ok(());
    }
    work.tick(regions.len())?;
    regions.sort_by(|a, b| {
        a.rect[1]
            .total_cmp(&b.rect[1])
            .then(a.rect[0].total_cmp(&b.rect[0]))
    });
    let mut cuts = Vec::new();
    for (i, a) in regions.iter().enumerate() {
        // Only spatial neighbors can bound a gutter. Keeping every pair's
        // midpoint would allocate O(n²) candidates on a hostile single row.
        for b in regions[i + 1..].iter().take(8) {
            work.tick(1)?;
            let (left, right) = if a.rect[0] < b.rect[0] {
                (a, b)
            } else {
                (b, a)
            };
            if (cy(left.rect) - cy(right.rect)).abs() < body
                && right.rect[0] - left.rect[2] >= 0.8 * body
            {
                cuts.push((left.rect[2] + right.rect[0]) * 0.5);
            }
        }
    }
    let mut best = None;
    let mut best_score = 0;
    if depth < 12 {
        for cut in unique(cuts) {
            let left = regions
                .iter()
                .filter(|r| r.rect[2] < cut)
                .collect::<Vec<_>>();
            let right = regions
                .iter()
                .filter(|r| r.rect[0] > cut)
                .collect::<Vec<_>>();
            work.tick(regions.len())?;
            // A table is a block of rows: on its own it can be one side of a
            // column cut (a table beside a prose column).
            let weight = |side: &[&Region]| {
                side.iter()
                    .map(|r| if r.node.is_some() { 2 } else { 1 })
                    .sum::<usize>()
            };
            if weight(&left) < 2
                || weight(&right) < 2
                || (left.len() + right.len()) * 3 < regions.len() * 2
            {
                continue;
            }
            let ly0 = left.iter().map(|r| r.rect[1]).fold(f64::INFINITY, f64::min);
            let ly1 = left
                .iter()
                .map(|r| r.rect[3])
                .fold(f64::NEG_INFINITY, f64::max);
            let ry0 = right
                .iter()
                .map(|r| r.rect[1])
                .fold(f64::INFINITY, f64::min);
            let ry1 = right
                .iter()
                .map(|r| r.rect[3])
                .fold(f64::NEG_INFINITY, f64::max);
            if ly0 > ry1 || ry0 > ly1 {
                continue;
            }
            let y_range = |items: &[&Region]| {
                let span = |r: &&Region| {
                    if r.node.is_some() {
                        (r.rect[1], r.rect[3])
                    } else {
                        (cy(r.rect), cy(r.rect))
                    }
                };
                let lo = items
                    .iter()
                    .map(|r| span(r).0)
                    .fold(f64::INFINITY, f64::min);
                let hi = items
                    .iter()
                    .map(|r| span(r).1)
                    .fold(f64::NEG_INFINITY, f64::max);
                hi - lo
            };
            if y_range(&left) < body * 0.5 || y_range(&right) < body * 0.5 {
                continue;
            }
            let score = weight(&left).min(weight(&right));
            if score > best_score {
                best = Some(cut);
                best_score = score;
            }
        }
    }
    if let Some(cut) = best {
        let mut left = Vec::new();
        let mut right = Vec::new();
        for r in regions {
            let spanning = r.rect[0] <= cut && r.rect[2] >= cut;
            if spanning {
                let (first, second) = if rtl {
                    (&mut right, &mut left)
                } else {
                    (&mut left, &mut right)
                };
                order(std::mem::take(first), body, depth + 1, rtl, out, work)?;
                out.push(None);
                order(std::mem::take(second), body, depth + 1, rtl, out, work)?;
                out.push(None);
                out.push(Some(r));
                out.push(None);
            } else if r.rect[2] < cut {
                left.push(r);
            } else {
                right.push(r);
            }
        }
        let (first, second) = if rtl { (right, left) } else { (left, right) };
        order(first, body, depth + 1, rtl, out, work)?;
        out.push(None);
        order(second, body, depth + 1, rtl, out, work)?;
        out.push(None);
    } else {
        let mut merged: Vec<Region> = Vec::new();
        for mut r in regions {
            if let Some(last) = merged.last_mut()
                && last.node.is_none()
                && r.node.is_none()
                && last.removed.is_none()
                && r.removed.is_none()
                && (last.lines[0].y - r.lines[0].y).abs() < 0.4 * body
            {
                last.lines[0].words.append(&mut r.lines[0].words);
                last.lines[0]
                    .words
                    .sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
                last.rect = union(last.rect, r.rect);
                last.lines[0].rect = last.rect;
            } else {
                merged.push(r);
            }
        }
        out.extend(merged.into_iter().map(Some));
    }
    Ok(())
}
