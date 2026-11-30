//! Bounded DocLang XML interchange (0.9 and 0.10). No inference or network.
//! The structured tree is retained, including custom vocabularies. This parser
//! checks XML safety and structural invariants, not every normative Schematron rule.
use crate::{Document, Error, Limits, Result, ir::Node, limits::Budget, structured::Element};
use quick_xml::{Reader, events::Event};
use std::collections::BTreeMap;
pub const NAMESPACE: &str = "https://www.doclang.ai/ns/v0";
pub const PROFILE_NAMESPACE: &str = "https://everruns.com/ns/markkit/ir/3";
fn invalid() -> Error {
    Error::Parser("Invalid or unsupported DocLang document".into())
}
fn name(value: &str) -> Result<String> {
    Ok(value.to_owned())
}
fn element(
    start: &quick_xml::events::BytesStart<'_>,
    _reader: &Reader<&[u8]>,
    id: String,
) -> Result<Element> {
    let mut attributes = BTreeMap::new();
    for a in start.attributes() {
        let a = a.map_err(|_| invalid())?;
        let key = name(a.key.as_ref())?;
        let val = a
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|_| invalid())?
            .into_owned();
        attributes.insert(key, val);
    }
    Ok(Element {
        name: name(start.name().as_ref())?,
        attributes,
        children: vec![],
        id,
    })
}
fn attach(stack: &mut [Element], root: &mut Option<Element>, e: Element) -> Result<()> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(Node::Element(e));
    } else if root.replace(e).is_some() {
        return Err(invalid());
    }
    Ok(())
}
pub fn parse(xml: &str, limits: &Limits) -> Result<Document> {
    limits.check_input(xml.len())?;
    if xml.chars().any(|c| !matches!(c, '\t' | '\r' | '\n' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')) { return Err(invalid()); }
    let budget = Budget::new(limits);
    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = true;
    let mut stack: Vec<Element> = vec![];
    let mut root = None;
    let mut serial = 0usize;
    loop {
        budget.check_time()?;
        match reader.read_event().map_err(|_| invalid())? {
            Event::Start(s) | Event::Empty(s) => {
                // Empty is handled below via the event's lexical closing delimiter.
                budget.add_nodes(1)?;
                if stack.len() >= limits.nesting_depth() {
                    return Err(crate::LimitExceeded::new(
                        crate::LimitKind::MaxNestingDepth,
                        "DocLang nesting exceeds limit",
                    )
                    .into());
                }
                serial += 1;
                let e = element(&s, &reader, format!("e{serial}"))?;
                let pos = reader.buffer_position() as usize;
                let empty = xml.as_bytes().get(pos.saturating_sub(2)..pos) == Some(b"/>");
                if empty {
                    attach(&mut stack, &mut root, e)?;
                } else {
                    stack.push(e);
                }
            }
            Event::End(_) => {
                let e = stack.pop().ok_or_else(invalid)?;
                attach(&mut stack, &mut root, e)?;
            }
            Event::Text(t) => {
                budget.add_nodes(1)?;
                let text = t.xml10_content().into_owned();
                if let Some(e) = stack.last_mut() {
                    e.children.push(Node::Text(text));
                } else if !text.trim().is_empty() {
                    return Err(invalid());
                }
            }
            Event::CData(t) => {
                budget.add_nodes(1)?;
                let text = t.xml10_content().into_owned();
                stack
                    .last_mut()
                    .ok_or_else(invalid)?
                    .children
                    .push(Node::Text(text));
            }
            Event::GeneralRef(r) => {
                budget.add_nodes(1)?;
                let raw = r.xml10_content();
                let text = quick_xml::escape::unescape(&format!("&{raw};"))
                    .map_err(|_| invalid())?
                    .into_owned();
                stack
                    .last_mut()
                    .ok_or_else(invalid)?
                    .children
                    .push(Node::Text(text));
            }
            Event::DocType(_) => return Err(invalid()),
            Event::Decl(_) if root.is_some() || !stack.is_empty() => return Err(invalid()),
            Event::Eof => break,
            Event::PI(_) => return Err(invalid()),
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(invalid());
    }
    let mut root = root.ok_or_else(invalid)?;
    if root.role() != "doclang" {
        return Err(invalid());
    }
    if let Some(version) = root.attributes.get("version")
        && !matches!(version.as_str(), "0.9" | "0.10")
    {
        return Err(invalid());
    }
    // Namespace-free Granite predictions are accepted. We declare the namespace
    // and the adapter-selected supported version on export, not a fabricated page.
    validate(&root, false, &mut vec![], &budget)?;
    if !root.name.contains(':') {
        root.attributes
            .entry("xmlns".into())
            .or_insert(NAMESPACE.into());
    }
    normalize(&mut root, false);
    Ok(Document::new(vec![Node::Element(root)]))
}
fn namespace<'a>(scopes: &[&'a BTreeMap<String, String>], prefix: &str) -> Option<&'a str> {
    let key = if prefix.is_empty() {
        "xmlns".into()
    } else {
        format!("xmlns:{prefix}")
    };
    scopes
        .iter()
        .rev()
        .find_map(|scope| scope.get(&key).map(String::as_str))
}
fn validate<'a>(
    e: &'a Element,
    custom: bool,
    scopes: &mut Vec<&'a BTreeMap<String, String>>,
    budget: &Budget,
) -> Result<()> {
    budget.check_time()?;
    // Borrow lexical scopes rather than copying an attacker-sized namespace map
    // for every child. Lookup is bounded by the parser's nesting limit.
    scopes.push(&e.attributes);
    let prefix = e.name.split_once(':').map(|(p, _)| p).unwrap_or("");
    let resolved = namespace(scopes, prefix);
    // Bare predictions are supported, but a bound foreign vocabulary must not
    // impersonate a standard element through its local name.
    if (!prefix.is_empty() && resolved.is_none())
        || (!custom && resolved.is_some_and(|v| v != NAMESPACE))
    {
        return Err(invalid());
    }
    for attribute in e.attributes.keys() {
        if let Some((prefix, _)) = attribute.split_once(':')
            && !matches!(prefix, "xml" | "xmlns")
            && namespace(scopes, prefix).is_none()
        {
            return Err(invalid());
        }
    }
    let role = e.role();
    let extension = custom || matches!(role, "custom" | "head");
    if !extension
        && !matches!(
            role,
            "doclang"
                | "text"
                | "heading"
                | "footnote"
                | "page_header"
                | "page_footer"
                | "field_region"
                | "field_heading"
                | "field_item"
                | "key"
                | "value"
                | "hint"
                | "list"
                | "table"
                | "index"
                | "tabular"
                | "formula"
                | "code"
                | "picture"
                | "marker"
                | "group"
                | "caption"
                | "track"
                | "cover"
                | "frame"
                | "audio"
                | "voice"
                | "chapter"
                | "label"
                | "thread"
                | "xref"
                | "href"
                | "description"
                | "summary"
                | "location"
                | "layer"
                | "src"
                | "content"
                | "hours"
                | "minutes"
                | "seconds"
                | "msecs"
                | "checkbox"
                | "bold"
                | "italic"
                | "underline"
                | "strikethrough"
                | "superscript"
                | "subscript"
                | "handwriting"
                | "rtl"
                | "fcel"
                | "ecel"
                | "ched"
                | "rhed"
                | "corn"
                | "srow"
                | "lcel"
                | "ucel"
                | "xcel"
                | "nl"
                | "ldiv"
                | "bdiv"
                | "page_break"
                | "default_resolution"
        )
    {
        return Err(invalid());
    }
    let locations = e
        .children
        .iter()
        .filter(|n| matches!(n,Node::Element(c) if c.role()=="location"))
        .count();
    if locations != 0 && locations != 4 {
        return Err(invalid());
    }
    for n in &e.children {
        if let Node::Element(c) = n {
            validate(c, extension, scopes, budget)?;
        }
    }
    scopes.pop();
    Ok(())
}
fn normalize(e: &mut Element, literal: bool) {
    let literal = literal || matches!(e.role(), "content" | "custom" | "head");
    for n in &mut e.children {
        match n {
            Node::Element(c) => normalize(c, literal),
            Node::Text(t) if !literal => {
                let mut out = String::new();
                let mut space = false;
                for c in t.chars() {
                    if matches!(c, ' ' | '\t' | '\r' | '\n') {
                        if !space {
                            out.push(' ');
                        }
                        space = true;
                    } else {
                        out.push(c);
                        space = false;
                    }
                }
                *t = out;
            }
            _ => {}
        }
    }
    if matches!(
        e.role(),
        "doclang" | "group" | "picture" | "list" | "table" | "index"
    ) {
        e.children
            .retain(|n| !matches!(n,Node::Text(t) if t.trim().is_empty()));
    }
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct Export {
    pub xml: String,
    pub profile: &'static str,
    pub warnings: Vec<String>,
}
fn esc(value: &str) -> String {
    quick_xml::escape::escape(value).into_owned()
}
fn valid_name(name: &str) -> bool {
    name.split(':').count() <= 2
        && name.split(':').all(|part| {
            !part.is_empty()
                && part.chars().enumerate().all(|(i, c)| {
                    c == '_'
                        || c.is_alphabetic()
                        || (i > 0 && (c.is_numeric() || matches!(c, '-' | '.')))
                })
        })
}
fn write_element(e: &Element, out: &mut String, depth: usize, limits: &Limits) -> Result<()> {
    if depth >= limits.nesting_depth() {
        return Err(invalid());
    }
    if !valid_name(&e.name) || e.attributes.keys().any(|k| !valid_name(k)) {
        return Err(invalid());
    }
    out.push('<');
    out.push_str(&e.name);
    for (k, v) in &e.attributes {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&esc(v));
        out.push('"');
    }
    if e.children.is_empty() {
        out.push_str("/>");
    } else {
        out.push('>');
        for n in &e.children {
            match n {
                Node::Element(c) => write_element(c, out, depth + 1, limits)?,
                Node::Text(t) => out.push_str(&esc(t)),
                _ => out.push_str(&legacy(n)?),
            }
        }
        out.push_str("</");
        out.push_str(&e.name);
        out.push('>');
    }
    if out.len() > limits.max_output_size {
        return Err(crate::LimitExceeded::new(
            crate::LimitKind::MaxOutputSize,
            "DocLang output exceeds limit",
        )
        .into());
    }
    Ok(())
}
fn legacy(n: &Node) -> Result<String> {
    fn seq(nodes: &[Node]) -> Result<String> {
        nodes.iter().map(legacy).collect()
    }
    let metadata = |kind: &str| -> Result<String> {
        let encoded = esc(&serde_json::to_string(n).map_err(|_| invalid())?);
        Ok(format!("<custom><mk:{kind}>{encoded}</mk:{kind}></custom>"))
    };
    let source = match n.source() {
        Some(source) => format!(
            "<custom><mk:source>{}</mk:source></custom>",
            esc(&serde_json::to_string(source).map_err(|_| invalid())?)
        ),
        None => String::new(),
    };
    Ok(match n {
        Node::Element(e) => {
            let mut out = String::new();
            write_element(e, &mut out, 0, &Limits::default())?;
            out
        }
        Node::Text(t) => format!("<content>{}</content>", esc(t)),
        Node::Heading {
            level, children, ..
        } => format!(
            "<heading level=\"{level}\">{source}{}</heading>",
            seq(children)?
        ),
        Node::Paragraph { children, .. } => format!("<text>{source}{}</text>", seq(children)?),
        Node::Bold { children } => format!("<bold>{}</bold>", seq(children)?),
        Node::Italic { children } => format!("<italic>{}</italic>", seq(children)?),
        Node::Strikethrough { children } => {
            format!("<strikethrough>{}</strikethrough>", seq(children)?)
        }
        Node::InlineCode(t) => format!("<code><content>{}</content></code>", esc(t)),
        Node::CodeBlock { language, code, .. } => format!(
            "<code>{}{source}<content>{}</content></code>",
            language
                .as_ref()
                .map(|l| format!("<label value=\"{}\"/>", esc(l)))
                .unwrap_or_default(),
            esc(code)
        ),
        Node::Math { tex } | Node::MathBlock { tex, .. } => {
            format!("<formula>{source}<content>{}</content></formula>", esc(tex))
        }
        Node::Link {
            url,
            title,
            children,
        } => format!(
            "<text><href uri=\"{}\"/>{}{}</text>",
            esc(url),
            title
                .as_ref()
                .map(|t| format!("<custom><mk:link_title>{}</mk:link_title></custom>", esc(t)))
                .unwrap_or_default(),
            seq(children)?
        ),
        Node::Image { src, alt } => format!(
            "<picture><custom><mk:alt>{}</mk:alt></custom><src uri=\"{}\"/></picture>",
            esc(alt),
            esc(src)
        ),
        Node::LineBreak => "<content>\n</content>".into(),
        Node::List {
            ordered,
            start,
            items,
            ..
        } => {
            let mut out = format!(
                "<list class=\"{}\">{}",
                if *ordered { "ordered" } else { "unordered" },
                metadata("list")?
            );
            for (i, item) in items.iter().enumerate() {
                out.push_str("<ldiv>");
                if let Some(checked) = item.checked {
                    out.push_str(&format!(
                        "<marker><checkbox class=\"{}\"/></marker>",
                        if checked { "selected" } else { "unselected" }
                    ));
                } else if *ordered {
                    out.push_str(&format!(
                        "<marker>{}.</marker>",
                        start.unwrap_or(1).saturating_add(i as u64)
                    ));
                }
                out.push_str("</ldiv>");
                out.push_str(&seq(&item.children)?);
            }
            out.push_str("</list>");
            out
        }
        Node::Table { headers, rows, .. } => {
            // Native OTSL carries the grid; the extension retains column alignment
            // and exact authored cell/source data. Bound the expanded span grid.
            let mut grid: Vec<Vec<Option<(usize, usize)>>> = vec![];
            let all: Vec<_> = std::iter::once(headers).chain(rows).collect();
            let mut cells = std::collections::BTreeMap::new();
            for (r, row) in all.iter().enumerate() {
                if r == 0 && row.is_empty() {
                    continue;
                }
                while grid.len() <= r {
                    grid.push(vec![]);
                }
                let mut col = 0;
                for cell in row.iter() {
                    while grid[r].get(col).is_some_and(Option::is_some) {
                        col += 1;
                    }
                    let h = cell.rowspan as usize;
                    let w = cell.colspan as usize;
                    if h == 0
                        || w == 0
                        || r.saturating_add(h).saturating_mul(col.saturating_add(w)) > 1_000_000
                    {
                        return Err(invalid());
                    }
                    cells.insert((r, col), cell);
                    for y in r..r + h {
                        while grid.len() <= y {
                            grid.push(vec![]);
                        }
                        let width = grid[y].len().max(col + w);
                        grid[y].resize(width, None);
                        for slot in grid[y].iter_mut().skip(col).take(w) {
                            if slot.is_some() {
                                return Err(invalid());
                            }
                            *slot = Some((r, col));
                        }
                    }
                    col += w;
                }
            }
            let mut out = format!("<table>{}", metadata("table")?);
            let width = grid.iter().map(Vec::len).max().unwrap_or(0);
            for (r, row) in grid.iter().enumerate() {
                if r == 0 && headers.is_empty() {
                    continue;
                }
                for c in 0..width {
                    match row.get(c).copied().flatten() {
                        Some((y, x)) if y == r && x == c => {
                            out.push_str(if r == 0 { "<ched/>" } else { "<fcel/>" });
                            out.push_str(&seq(&cells[&(y, x)].children)?);
                        }
                        Some((y, _)) if y == r => out.push_str("<lcel/>"),
                        Some((_, x)) if x == c => out.push_str("<ucel/>"),
                        Some(_) => out.push_str("<xcel/>"),
                        None => out.push_str("<ecel/>"),
                    }
                }
                out.push_str("<nl/>");
            }
            out.push_str("</table>");
            out
        }
        Node::Figure {
            children, caption, ..
        } => format!(
            "<group><label value=\"markkit_figure\"/>{}{source}{}</group>",
            caption
                .as_ref()
                .map(|c| seq(c).map(|v| format!("<caption>{v}</caption>")))
                .transpose()?
                .unwrap_or_default(),
            seq(children)?
        ),
        // These authored semantics have no standard DocLang equivalent. The
        // extension is explicit; readable body content remains available.
        _ => {
            let markdown = crate::MarkdownRenderer::new().render(&Document::new(vec![n.clone()]));
            format!(
                "<text>{}<content>{}</content></text>",
                metadata("node")?,
                esc(&markdown)
            )
        }
    })
}
/// Export a native tree without discarding vocabulary. Authored Markkit nodes
/// use a versioned extension with their exact JSON and readable content.
pub fn export(doc: &Document, limits: &Limits) -> Result<Export> {
    let mut xml = String::new();
    if let [Node::Element(root)] = doc.nodes.as_slice()
        && root.role() == "doclang"
    {
        write_element(root, &mut xml, 0, limits)?;
        return Ok(Export {
            xml,
            profile: "doclang",
            warnings: vec![],
        });
    }
    xml.push_str(&format!(
        "<doclang xmlns=\"{NAMESPACE}\" xmlns:mk=\"{PROFILE_NAMESPACE}\" version=\"0.10\">"
    ));
    for n in &doc.nodes {
        match n {
            Node::Element(e) => write_element(e, &mut xml, 1, limits)?,
            Node::Text(_) => xml.push_str(&format!("<text>{}</text>", legacy(n)?)),
            _ => xml.push_str(&legacy(n)?),
        };
        if xml.len() > limits.max_output_size {
            return Err(crate::LimitExceeded::new(
                crate::LimitKind::MaxOutputSize,
                "DocLang output exceeds limit",
            )
            .into());
        }
    }
    xml.push_str("</doclang>");
    Ok(Export {
        xml,
        profile: "markkit-ir-3",
        warnings: vec!["markkit_extension_required_for_authored_node_semantics".into()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_roundtrip_preserves_structure_and_metadata() {
        let input = r#"<doclang version="0.9"><heading level="2">Title</heading><text><custom xmlns:x="urn:test"><x:sheet>Sales</x:sheet></custom>Hello <bold>world</bold>.</text><list><ldiv/>First<ldiv/>Second</list></doclang>"#;
        let doc = parse(input, &Limits::default()).unwrap();
        let out = export(&doc, &Limits::default()).unwrap();
        let again = parse(&out.xml, &Limits::default()).unwrap();
        assert_eq!(doc, again);
        let md = crate::MarkdownRenderer::new().render(&doc);
        assert!(md.contains("## Title"));
        assert!(md.contains("**world**"));
        assert!(md.contains("First"));
        assert!(!md.contains("Sales"));
    }
    #[test]
    fn namespace_scopes_restore_and_validation_obeys_deadline() {
        let xml = format!(
            "<d:doclang xmlns:d='{NAMESPACE}'><d:text><d:custom><metadata xmlns:d='urn:custom'><d:record>metadata</d:record></metadata></d:custom>First</d:text><d:text>Second</d:text></d:doclang>"
        );
        let document = parse(&xml, &Limits::default()).unwrap();
        assert!(
            crate::structured::projection(&document)
                .markdown
                .contains("Second")
        );
        let Node::Element(root) = &document.nodes[0] else {
            panic!("expected root")
        };
        let limits = Limits::default().timeout(std::time::Duration::ZERO);
        assert!(matches!(
            validate(root, false, &mut vec![], &Budget::new(&limits)),
            Err(Error::ResourceLimit(_))
        ));
    }
    #[test]
    fn no_synthetic_geometry() {
        let doc = parse("<doclang><text>Hello</text></doclang>", &Limits::default()).unwrap();
        let f = crate::structured::fragments(&doc);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].page, None);
        assert_eq!(f[0].bbox, None);
    }
    #[test]
    fn namespace_identity_and_default_resolution() {
        for xml in [
            "<evil:doclang/>",
            "<doclang xmlns='urn:evil'/>",
            "<doclang><x:text xmlns:x='urn:evil'>hidden</x:text></doclang>",
        ] {
            assert!(parse(xml, &Limits::default()).is_err());
        }
        let xml = format!(
            "<d:doclang xmlns:d='{NAMESPACE}'><d:head><d:default_resolution width='1000' height='2000'/></d:head><d:text><d:location value='100'/><d:location value='200'/><d:location value='500'/><d:location value='1000'/>Visible</d:text></d:doclang>"
        );
        let doc = parse(&xml, &Limits::default()).unwrap();
        assert_eq!(
            crate::structured::fragments(&doc)[0].bbox,
            Some([0.1, 0.1, 0.5, 0.5])
        );
        assert_eq!(
            parse(
                &export(&doc, &Limits::default()).unwrap().xml,
                &Limits::default()
            )
            .unwrap(),
            doc
        );
    }
    #[test]
    fn rejects_dtd_bad_xml_and_budgets() {
        for xml in [
            "<!DOCTYPE doclang [<!ENTITY x SYSTEM 'file:///etc/passwd'>]><doclang><text>&x;</text></doclang>",
            "<doclang><text></doclang>",
            "<doclang><text>&unknown;</text></doclang>",
            "<doclang version=\"9.0\"/>",
            "<doclang><text>bad\0character</text></doclang>",
            "<doclang><?xml version='1.0'?></doclang>",
        ] {
            assert!(parse(xml, &Limits::default()).is_err());
        }
        assert!(
            parse(
                "<doclang><text>hello</text></doclang>",
                &Limits::default().max_nodes(1)
            )
            .is_err()
        );
        assert!(
            parse(
                "<doclang><text>hello</text></doclang>",
                &Limits::default().max_nesting_depth(1)
            )
            .is_err()
        );
    }
    #[test]
    fn safe_markdown_and_literal_code() {
        let doc=parse(r#"<doclang><text><href uri="javascript:alert(1)"/>&lt;script&gt;bad&lt;/script&gt;</text><code><content>if x:
  print(x)</content></code></doclang>"#,&Limits::default()).unwrap();
        let md = crate::MarkdownRenderer::new().render(&doc);
        assert!(!md.contains("](javascript:"));
        assert!(md.contains("  print(x)"));
    }
    #[test]
    fn projections_retain_cross_reference_labels_and_all_printed_captions() {
        let xml = "<doclang><group><caption>Group caption</caption><text><xref thread_id='7'/>See Figure seven</text></group><table><caption>Table caption</caption><fcel/>Cell<nl/></table><picture><caption>First caption</caption><caption>Second caption</caption></picture></doclang>";
        let document = parse(xml, &Limits::default()).unwrap();
        let text = crate::structured::projection(&document).markdown;
        for content in [
            "Group caption",
            "See Figure seven",
            "Table caption",
            "First caption",
            "Second caption",
        ] {
            assert!(text.contains(content), "Missing: {content}");
        }
    }
    #[test]
    fn legacy_export_declares_extensions() {
        let doc = Document::new(vec![Node::paragraph(vec![Node::Text("Hello".into())])]);
        let out = export(&doc, &Limits::default()).unwrap();
        assert_eq!(out.profile, "markkit-ir-3");
        assert!(!out.warnings.is_empty());
        assert!(parse(&out.xml, &Limits::default()).is_ok());
    }
    #[test]
    fn authored_exchange_preserves_titles_sources_and_exact_list_semantics() {
        let list = Node::List {
            ordered: true,
            start: Some(7),
            items: vec![crate::ir::ListItem::task(
                vec![Node::paragraph(vec![Node::Text("Task".into())])],
                true,
            )],
            source: Some(Box::new(crate::ir::Source::sheet(
                "Sales",
                Some("B2:C3".into()),
            ))),
        };
        let paragraph = Node::paragraph(vec![Node::Link {
            url: "https://example.com".into(),
            title: Some("Account & payment".into()),
            children: vec![Node::Text("Pay".into())],
        }])
        .with_source(crate::ir::Source::path("/html[1]/body[1]/p[1]"));
        let doc = Document::new(vec![paragraph, list.clone()]);
        let xml = export(&doc, &Limits::default()).unwrap().xml;
        let imported = parse(&xml, &Limits::default()).unwrap();
        let again = export(&imported, &Limits::default()).unwrap().xml;
        assert!(again.contains("mk:link_title"));
        assert!(again.contains("Account &amp; payment"));
        assert!(again.contains("B2:C3"));
        assert!(again.contains("/html[1]/body[1]/p[1]"));
        let mut exact = None;
        imported.visit(&mut |node| {
            if let Node::Element(e) = node
                && e.name == "mk:list"
            {
                exact = Some(e.text());
            }
        });
        assert_eq!(serde_json::from_str::<Node>(&exact.unwrap()).unwrap(), list);
        assert!(
            crate::structured::fragments(&imported)
                .iter()
                .all(|f| f.page.is_none() && f.bbox.is_none())
        );
    }
}
