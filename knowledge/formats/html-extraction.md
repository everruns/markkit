---
type: Subsystem Design
title: HTML Extraction
description: HTML to Markdown conversion covering element mapping, stripping, whitespace normalization, and depth limits.
tags:
  - markkit
  - html
  - extraction
---

# HTML Extraction

## Overview

HTML-to-markdown is the primary extraction path. It must handle real-world
HTML from the web: malformed markup, complex layouts, embedded scripts, etc.

## Approach

1. **Parse** with html5ever for spec-compliant DOM construction
2. **Clean** by removing non-content elements (nav, footer, script, style, ads)
3. **Extract** content using CSS selectors or readability heuristics
4. **Convert** DOM nodes to markdown elements
5. **Normalize** whitespace, collapse empty lines, clean up formatting

## Tree Builders (`html_renderer`)

`MarkkitBuilder::html_renderer` (`HtmlRenderer`; CLI `--html-renderer`,
Python `html_renderer=`, Node/WASM `htmlRenderer`) picks how the element tree
is built. Every later step (`convert_dom`, readability, metadata, limits) is
shared, so the choice cannot change output rules.

| Mode | Builder | Input it handles |
|---|---|---|
| `tree` (default) | html5ever (spec tree builder) after `cap_nesting` | everything |
| `streaming` | `html/stream.rs`, one pass | its subset; anything else is `Error::HtmlParse` naming the construct and byte offset |
| `auto` | `streaming`, else html5ever | everything, byte-identical to `tree` |

The streaming builder tokenizes and builds in one pass and produces the same
`Html` arena html5ever's sink would (same nodes, names, attributes, merged
text), mirroring html5ever 0.40's insertion modes for: implied
`html`/`head`/`body`, doctype, comments and bogus comments, head content
(`title`, `meta`, `link`, `base`, `style`, `script`, `noscript` with scripting
off), in-body rules (block elements closing `p`, `li`/`dd`/`dt`, headings,
`pre`/`listing`/`textarea` LF, void elements, forms and the form pointer,
`select`/`option`, raw-text and RCDATA elements, `</p>`/`</br>` quirks, generic
end tags stopping at special elements), tables (`table`, `caption`, sections, rows,
cells, `colgroup`/`col`, implied `tbody`/`tr`, whitespace-only table text,
hidden inputs, quirks-mode `p` handling for no doctype and `<!DOCTYPE html>`),
`template` (contents in their fragment, "in template" mode, template
as a scope boundary, form pointer left alone inside it), and SVG foreign content (tag/attribute case fixes, xlink/xml/xmlns
namespaces, self-closing tags, end tags).

It models the list of active formatting elements as html5ever does
(markers at cells and templates, Noah's ark, reconstruction before text and
the same start tags, the adoption agency algorithm for formatting end tags,
`<a>` inside `<a>` and nested `nobr`). Bounds keep it linear: more than 64
list entries, a reconstruction past twice the nesting cap, or an adoption
across SVG is declined.

It declines (and `auto` re-parses with html5ever) on: table parts
directly inside `template` and a `template` left open at the end,
framesets, `plaintext`, `applet`/`marquee`/`object`, ruby, MathML, HTML tags
inside SVG and tags inside SVG `title`/`desc`/`foreignObject`, foster-parented
table content, `<!--` then `<script` inside a script, `\0`,
a tag cut off by the end of input, other doctypes when a table opens inside `p`, and input whose
nesting `cap_nesting` would cut. The cap is replayed on a shadow stack, so
streaming never needs the pre-pass.

Parity is checked by tree dumps against html5ever (fixed cases, random tag
soup, random tables: `html::stream::tests`), Markdown on fixtures and eval
pages under four configurations (`tests/html_renderer.rs`), and the
`html_renderer` fuzz target. Speed on the 70-page WCXB PR slice: 56 pages
take the fast path; total 364 → 210 ms (1.7x), 2-3x per accepted page.
With `template` support: 61 of 70.

Tokenizer parse errors are accepted the way html5ever's tokenizer recovers:
`"`/`'`/`<`/`=` kept inside tag and attribute names, `"`/`'`/`<`/`=`/`` ` ``
inside unquoted values, a leading `=` in an attribute name, a stray `/` in a
tag ignored, `</>` dropped, `</` + non-letter as a bogus comment, numeric
references without `;` or out of range (U+FFFD, C1 → Windows-1252, other
controls kept) and legacy named references without `;` (not in attributes
before an alphanumeric or `=`). On the 1,361-page WCXB dev set this took
streaming from 1,125 to 1,220 pages. `HtmlPage::html()` never re-serializes
an element or attribute name outside `[A-Za-z0-9-_:.]` (the element is
unwrapped, the attribute dropped).

With the formatting list: 1,291 of 1,361 dev pages stream; with `caption`
("in caption" mode, a formatting marker): 1,312 (96%), 2.7x faster than
`tree` in total, same Markdown on every page. Script data follows the
spec's escaped and double-escaped states (`nesting::script_end`, shared with
`cap_nesting`), so `<script><!--document.write("<script>…</script>")-->`
streams too: 1,314 pages, and all 70 of the PR slice. Remaining fallbacks:
`object` (8), unusual comments, `script`/`style` after `</head>`, a char
reference right after `<textarea>`.

Cost notes (2027-01-01; callgrind per pass over the 70 WCXB PR-slice pages,
shipping release profile: 1,257M instructions before PR 170, 593M after it;
fcb, the external comparison target, takes about 430M. Wall, `just bench
html_renderer --fcb`: 1.47 → 0.59 ms per page geomean, fcb 0.36 ms):

- Tree layout (`dom.rs`): nodes are slots with `u32` links, a local-name atom
  and a namespace index (HTML, SVG, MathML, then any other). Attributes live
  in one array per page, each element's as one run; a reopened formatting
  element shares its original's run (runs are never edited in place: adding
  attributes to `<html>`/`<body>` copies the run to the end first). Text and
  attribute values are spans of one text store that starts with a copy of
  the page; decoded values and html5ever's text are appended (headroom of a
  quarter page keeps the first append from copying the page). Adjacent text
  spans merge without copying; otherwise the earlier span moves to the
  store's tail once.
- Tag and attribute names up to 16 bytes go through a 512-slot direct-mapped
  cache keyed by the name loaded as one `u128` and lower-cased eight bytes at
  a time (names hold no NUL, so zero padding keeps lengths apart); names up to
  64 bytes use a second 256-slot table keyed by their lower-cased text. The
  cache also holds the builder's tag class, so a hit is an integer compare.
- `decode` jumps between `&`/CR/NUL with `memchr3`; `amp`, `quot`, `lt`,
  `gt`, `nbsp`, `apos` with `;` skip the named-entity table, and legacy
  names without `;` are looked up only up to the longest one (6 bytes).
- The builder's stack entries carry scope bits, so `in_scope` is one AND per
  entry; element names compare as atoms. The formatting list keeps element
  ids and names only (attributes are read from the tree when needed).
- `Html::select` with a selector whose subjects all name `base`, `meta`,
  `link`, `script` or `title` walks a per-page list of those elements (built
  once, document order); metadata and the document base use only such
  selectors. `Selector::matches` rejects on the subject's tag atom first,
  inlined; foreign names keep the case-insensitive path.
- Conversion: hot attribute lookups (`class`, `role`) compare atoms; class
  probes look for the token with `memchr` before splitting; whitespace
  collapse is one pass for ASCII. Render: edge text is trimmed in place and
  `safe_destination` returns printable ASCII URLs with nothing to escape
  unchanged (a `&` that starts no entity included); the scheme check reads
  plain ASCII schemes in place. Block wrappers and inline wrappers convert
  into the parent's node list and normalize that tail in place. Exclude
  selectors read the element name once; a bare type selector is decided by
  the atom. Nested list, quote and footnote bodies render into pooled
  buffers. On `http(s)` pages a plain path reference (no dot segments, only
  characters no resolution step changes) resolves by concatenation;
  `fast_join_matches_join*` tests hold it to the general join.
- Inlining matters: the DOM views (`NodeRef::value`, `ElementRef::value`,
  `Tree::str`) are `#[inline(always)]` in optimized builds (in debug builds
  forced inlining grew the recursive converters' frames to ~6.5 KB and a
  nesting-capped test overflowed its 2 MB stack); measure with the workspace release
  profile (thin LTO, one codegen unit), a default-profile build inlines
  differently and misleads.
- Tried and dropped (no gain): a scalar look-ahead before `memchr3` in
  `decode`, a byte loop for short quoted attribute values, searching the page
  for `katex` once to skip class probes (the search cost more than it saved),
  parsing JSON-LD lazily (metadata always needs it), a name cache kept across
  pages (2M). A one-pass Markdown writer without the IR cannot keep output
  identical: the renderer chooses blank lines and list tightness by looking
  at the next converted node, and renders a nested list to inspect its first
  line.

## Parsed Pages (`parse_html_page`)

`Markkit::parse_html_page(html, base_url)` (Rust, `html` feature) parses once
and returns an `HtmlPage` for embedders that pick and filter content
themselves (Fetchkit; design agreed 2026-12-31). Module `html/page.rs`.

- `title()`, `metadata()`: as `extract_document`.
- `events()`: `Start`/`Text`/`End` over the finished arena from `<html>`
  down, `<head>` included; comments, doctypes and template contents left
  out. Same for every `html_renderer` (the `auto` fallback is invisible).
- `ElementView`: `name`, `attr(s)`, `key` (`NodeKey`), `parent`,
  `ancestors`, `depth`, `hidden()` (non-content, `head`, hidden by
  attribute/style, or inside one), `matches(&CssSelector)`, `text_len()`
  (rendered words). Both read one per-page index (words + hidden flags)
  built in a single pass on first use; `hidden()` is O(1).
- `markdown`/`text`/`html(node, &RenderOptions, &mut dyn HtmlFilter)`:
  render a node (`None`: body). The filter returns `Keep`, `Skip`, `Unwrap`
  or `As(ElementAction)` where element rules act, after excludes and the
  hidden check (it cannot reveal hidden content), once per element per
  render. `RenderOptions::exclude_selectors` replaces the builder's for one
  render. `html()` re-serializes: escaped, comments, non-content and hidden
  elements dropped, `on*` attributes and `javascript:`/`vbscript:`/`data:`
  URLs removed.
- Limits: input size, `max_nodes`, nesting cap at parse; each render has a
  fresh deadline and `max_output_size`.
- `HtmlPage` is not `Send` (html5ever tendrils are non-atomic; no `unsafe`
  in the crate): parse and render in one synchronous step.
- Not yet: chunked input (whole page only, by choice), text rewriting in
  the filter, bindings (Rust only).

## Element Mapping

| HTML | Markdown |
|------|----------|
| `<h1>`–`<h6>` | `#`–`######` |
| `<p>` | Paragraph (double newline) |
| `<a href>` | `[text](url)` |
| `<img>` | `![alt](src)` |
| `<ul>/<ol>` | `- item` / `1. item` |
| `<blockquote>` | `> text` |
| `<pre><code>` | Fenced code block |
| `<table>` | GFM table (alignment, spans laid out) |
| `<dl>` | Term paragraph followed by an unordered list of definitions |
| `<li><input type=checkbox>` | `- [x] item` |
| `<figure>` + `<figcaption>` | content + `*caption*` |
| footnote refs / sections | `[^1]` / `[^1]: body` |
| `<math>`, KaTeX, MathJax | `` $`tex`$ `` / ` ```math ` block |
| `<em>/<i>` | `*text*` |
| `<strong>/<b>` | `**text**` |
| `<del>/<s>` | `~~text~~` |

## Complete Element Mapping

### Block Elements

| HTML Element | IR Node | Edge Cases |
|-------------|---------|------------|
| `<h1>`-`<h6>` | `Heading { level, children }` | Empty heading -> elided. Level parsed from tag name. Inline children only. |
| `<p>` | `Paragraph { children }` | Empty paragraph -> elided. Whitespace-only -> elided. |
| `<ul>` | `List { ordered: false }` | Only `<li>` direct children collected. Empty list -> elided. |
| `<ol>` | `List { ordered: true, start }` | `start` attr parsed as `u64`. Missing/invalid -> `None` (defaults to 1 in renderer). |
| `<li>` | `ListItem { children, checked }` | Can contain mixed block+inline. Empty items skipped. A leading `<input type=checkbox>` (directly or in the first `<p>`/`<label>`) sets `checked` from the `checked` attribute. |
| `<blockquote>` | `BlockQuote { children }` | Nested blockquotes supported. Empty -> elided. |
| `<pre>` | `CodeBlock { language, code }` | If contains `<code>`, language extracted from `class`. Otherwise raw text. |
| `<pre><code>` | `CodeBlock { language, code }` | Language from `language-*` or `lang-*` class prefix. |
| `<code>` (not in pre) | `InlineCode(String)` | Inline context only. |
| `<table>` | `Table { alignments, headers, rows }` | First `<thead>` row, or a leading all-`<th>` row, becomes headers. Cells are direct `<th>`/`<td>` children of a row (row-header `<th>` kept). `colspan` clamped 1-1000, `rowspan` 1-65534 (`0` = 65534). Alignment per grid column from header `style="text-align:…"` or `align`. Empty table -> elided. |
| `<dl>` | `DefinitionList { items }` | `<dt>` starts an item (consecutive `<dt>`s join with a line break); each `<dd>` adds a definition. `<div>` wrappers walked. Empty -> elided. |
| `<figure>` | `Figure { children, caption }` | Only when a direct non-empty `<figcaption>` exists; otherwise transparent. Inline-only content wrapped in `Paragraph`. |
| footnote section | `FootnoteDefinition { label, children }` per `<li>` | `section`/`div`/`aside`/`ol` with `data-footnotes`, `role=doc-endnotes|doc-footnotes`, or class `footnotes` (GitHub, Pandoc). Label from the matching reference (by `<li id>`), else 1-based position. Headings/`<hr>` in the section dropped. |
| `<hr>` | `ThematicBreak` | Always rendered as `---`. |
| `<br>` | `LineBreak` | Renders as two trailing spaces + newline. |

### Inline Elements

| HTML Element | IR Node | Edge Cases |
|-------------|---------|------------|
| `<strong>`, `<b>` | `Bold { children }` | Empty -> elided. |
| `<em>`, `<i>` | `Italic { children }` | Empty -> elided. |
| `<del>`, `<s>`, `<strike>` | `Strikethrough { children }` | Empty -> elided. |
| `<a href>` | `Link { url, title, children }` | When `preserve_links=false`, unwrapped to children. Empty -> elided. Missing href -> empty string. |
| `<img>` | `Image { src, alt }` | When `preserve_images=false`, elided entirely. Missing attrs -> empty strings. |
| `<math>` | `Math { tex }` / `MathBlock { tex }` | TeX from `<annotation encoding="application/x-tex">`; `display="block"` -> block. Same for KaTeX `.katex` (inline) / `.katex-display` (block) and MathJax `<mjx-container display="true">` wrappers, whose visual HTML is dropped. No TeX annotation -> collapsed text content. |
| footnote `<a>` | `FootnoteReference { label }` | `<a href="#id">` with `data-footnote-ref`, `role=doc-noteref`, or class `footnote-ref`. Label = link text without `[]` (else target id). Back-links (`data-footnote-backref`, `role=doc-backlink`, `.footnote-back[ref]`) dropped. |

### Transparent Container Elements

These elements are structurally transparent -- their children are processed
as if the container were not present.

| Element | Behavior |
|---------|----------|
| `<div>` | Children collected. Single child -> unwrapped. All inline -> wrapped in Paragraph. Mixed block+inline -> elided (None). |
| `<section>` | Same as div. |
| `<article>` | Same as div. |
| `<main>` | Same as div. |
| `<span>` | Same as div. |
| `<form>`, `<fieldset>`, `<center>`, `<hgroup>`, `<search>`, `<address>` | Same as div (ASP.NET wraps the whole body in `<form>`; its controls stay non-content). |
| `<header>`, `<footer>`, `<nav>`, `<aside>` | Same as div when not excluded (the default excludes drop all four). |
| custom elements (name with `-`, e.g. `<app-root>`) | Same as div. |
| `<noscript>` | Same as div when it holds at least 50 words (Discourse serves whole threads there) and its first 12 words are not already in the page outside noscript (Next.js repeats the rendered article there); otherwise dropped (tracking pixels, "enable JavaScript", duplicates). |

In block context these containers are transparent: their children are converted in
place, and a block-level one (all but `span` and custom elements) keeps its inline text
as its own paragraph (`<div>a</div><div>b</div>` is two paragraphs), so a `<span>` or `<form>` wrapping a whole article keeps its headings and
paragraphs (HubSpot's `<span class="hs_cos_wrapper">`). In inline context (inside a
link, emphasis or table cell) they are flattened, with a space between block-level
ones: a listing card `<a><div><img></div><div><h2>Title</h2><p>Seller</p></div></a>`
becomes `[![…](…) Title Seller](…)`. A block element in inline context is also set off
by spaces, never doubled.

No JavaScript runs, so html5ever parses with scripting disabled: `<noscript>` content is
markup, as a no-JS browser sees it.
| `<figure>` | Same as div when it has no `<figcaption>` (see `Figure` above). |
| `<figcaption>` | Same as div. |

### Non-Content Elements (Always Stripped)

These produce no IR output regardless of content:

```
script, style, iframe, object, embed,
input, button, select, textarea,
svg, canvas, video, audio, source, track, map, area,
template, noembed, noframes
```

### Unknown Elements

Any element not listed above: inline children extracted. Single child -> unwrapped.
Multiple inline children -> wrapped in Paragraph. Empty -> elided.

## Whitespace Normalization

The `collapse_whitespace` function normalizes text nodes:

1. Consecutive whitespace characters (space, tab, newline, etc.) collapsed to single space
2. Leading whitespace: preserved as single space if original had leading whitespace AND result is non-empty
3. Trailing whitespace: preserved as single space if original had trailing whitespace AND result is non-empty
4. Whitespace-only text nodes: if adjacent to existing content, emit single space; otherwise elided

Block-context normalization (`normalize_blocks`, applied to the document body,
blockquote children and list-item children): when a node list contains any block,
whitespace-only inline runs between blocks are dropped and remaining inline runs
are wrapped in a `Paragraph` with edge whitespace trimmed. This is what keeps
indented source (`<body>\n  <h1>A</h1>\n  <p>B</p>`) rendering as `# A\n\nB`
instead of `# A\n B`. Pure-inline lists are left untouched, so whitespace between
inline siblings survives.

Trimming at render time:
- `trim_trailing_inline`: strips leading/trailing spaces from inline content within headings and paragraphs
- `normalize_output`: collapses multiple blank lines to one, trims document-level leading/trailing blanks

## Depth Limiting

Limit: `limits.max_nesting_depth` (default 256, clamped to `HARD_MAX_NESTING_DEPTH` = 512)

Behavior at depth limit:
- `convert_children`: flattens the subtree to its text (`flat_text`: iterative, skips the
  content of non-content elements such as `script`, `style`, `template`, `input`, and of
  hidden elements unless `include_hidden_content`), trims,
  emits a single `Text` node
- `convert_element`, `collect_inline`: same
- Empty text at depth limit -> elided

Before html5ever runs, `html::nesting::cap_nesting` pre-scans the raw HTML and drops start
tags (and paired end tags) that would nest deeper than `max_nesting_depth + 8`, keeping their
text; non-content elements past the cap, and hidden ones (raw-attribute check with the
walker's T9 rules, entities not decoded) unless `include_hidden_content`, are dropped whole. html5ever's tree builder is
quadratic in depth (most start tags scan the open-element stack), so this keeps parsing
linear. Comments, quoted attributes and raw-text elements are skipped; void and optional-end
elements (`p`, `li`, `td`, ...) are not counted; table parts close implicitly. Input that
never reaches the cap is passed through unchanged (no copy).

Tables use direct structure only: header = first `<tr>` of the first direct `<thead>`; body
= direct `<tr>` children and `<tr>` children of direct `<tbody>` sections. Rows of nested
tables stay in the nested table.

Prevents stack overflow and super-linear time on adversarial nesting. Tested with 64 000
nested `<div>`s, 20 000 unclosed nested tables, and script/style past the limit.

## Memory

The arena DOM (`html/dom.rs`, about 100 bytes per node: `u32` links plus the node) dominates peak heap. `parse_tree` pre-sizes
the node arena from a byte scan (start tags plus text runs, clamped to `len / 4` and 2^18
nodes; the streaming builder counts `<` instead) instead of letting it double, inline node lists are sized from the child count, and
whitespace-only text nodes allocate nothing. Bench pages peak at 16-20x input (was 25x).

## Exclude Selector Defaults

Default `exclude_selectors` in `MarkkitBuilder::default()`:

```
nav, footer, header, aside, script, style
```

These are CSS selectors matched by markkit's own matcher (`html/select.rs`). Elements
matching any exclude selector are skipped entirely (no children processed).

Supported selector syntax (anything else is a parse error: `html_rule` fails with
`Error::HtmlParse`, an invalid include/exclude entry is skipped): type and `*`, `#id`,
`.class`, `[attr]` and `=`, `~=`, `|=`, `^=`, `$=`, `*=` with optional `i`/`s` flag;
descendant, `>`, `+`, `~`; selector lists; `:not()`, `:is()`, `:where()`; `:first-child`,
`:last-child`, `:only-child`, `:first-of-type`, `:last-of-type`, `:only-of-type`,
`:nth-child()`, `:nth-last-child()`, `:nth-of-type()`, `:nth-last-of-type()` (`an+b`, `odd`,
`even`), `:empty`, `:root`. Not supported: namespaces, pseudo-elements, `:has()`, state
pseudo-classes (`:hover`, `:checked`, ...). Element and attribute names match
case-insensitively, values, classes and ids case-sensitively. Limits: 4 KiB, 256 compound
selectors, 16 levels of `:not`/`:is`.

Note: `script` and `style` are also in the non-content element list in the parser,
providing defense-in-depth.

## Hidden Content

Elements a reader never sees are skipped by default (threat model T9): `hidden`
(except `until-found`), `aria-hidden="true"`, inline `display:none`,
`visibility:hidden|collapse`, `opacity:0`, `font-size:0`, and `<template>`.
`include_hidden_content(true)` renders them. Exclude selectors and the hidden check
also apply to `<li>`, `<tr>`, `<th>` and `<td>`; an excluded cell renders empty.

## Content Extraction Strategies

- **CSS selectors** (implemented): include/exclude selectors, with the defaults below
- **Full page** (implemented): no include selector converts the whole body minus excludes
- **Main content** (`main_content(true)`, CLI `--main-content`; off by default): Readability-style
  scorer in `html/readability.rs`. Include selectors win over it. Algorithm:
  1. One iterative traversal of `<body>`; subtrees matching exclude selectors or "unlikely"
     class/id/role (`sidebar`, `comment`, `share`, `related`, `banner`, `cookie`, tokens `ad`/`nav`,
     roles `navigation`/`complementary`/`dialog`...) are skipped unless the class also says
     `content`/`article`/`main`/`post`/...
  2. Paragraph-like blocks (`p`, `pre`, `blockquote`, leaf `div`/`section`/`td`) with >= 25 chars
     score `1 + commas + min(floor(chars/100), 3)`, credited to parent (1), grandparent (1/2),
     great-grandparent (1/3). Ancestors start from a tag score (`article`/`main` +10, `div` +5,
     lists -3, headings -5) plus +-25 for positive/negative class/id words.
  3. Top 10 by raw score are scaled by `1 - link density` (fragment links count 30%); best wins.
  4. Winner's siblings are kept when their scaled score >= max(10, 0.2 x winner), or when a
     `<p>` reads like prose (> 80 chars and link density < 0.25, or a link-free sentence).
  5. Under 140 chars of chosen text, no candidate, or `<body>` itself winning: fall back to the
     full body. Inside the chosen content, unlikely subtrees are dropped as well.
  Headings above the article container (page `<h1>`) are usually outside it; the title is in
  `Extraction::title`. Fixture: `news_page.html` -> `news_page.main.md`.

## Element Rules

`MarkkitBuilder::html_rule(selector, ElementAction)` (or `html_rules` from
JSON; CLI `--rules file.json`) maps matching elements without code. Rules are
compiled once per parse; an invalid selector fails with `Error::HtmlParse`.
They run after `exclude_selectors` and before every built-in mapping
(including figure, footnote and math handling), in block and inline context;
the first matching rule wins.

| `action` | Result |
|----------|--------|
| `skip` | Element and content dropped |
| `unwrap` | Element ignored, children converted in place |
| `heading` (`level`) | `Heading` (level clamped 1-6) from inline content |
| `paragraph` | `Paragraph` from inline content |
| `block_quote` (`title?`) | `BlockQuote` of block content, optional `**title**` first line (callouts) |
| `code_block` (`language?`) | `CodeBlock` from raw text |
| `inline_code` | `InlineCode` from collapsed text |
| `bold`, `italic` | Inline emphasis |
| `text` | Collapsed text only |

Empty results are elided like built-ins. At the nesting limit (`limits.max_nesting_depth`) rules are ignored and
the subtree is flattened as usual. Rule files are embedder configuration,
trusted like code; untrusted HTML cannot add rules.

## Page Metadata

`extract_document` on HTML fills `Extraction::title` and `Extraction::metadata`
(`html/metadata.rs`) from the same parsed DOM; `extract_html*` return Markdown only.
Metadata never changes the Markdown. First present source wins:

| Field | Sources, in priority order |
|-------|----------------------------|
| `title` | `og:title`, `twitter:title`, JSON-LD `headline`, `<title>`, `dc.title`, JSON-LD `name` |
| `description` | `og:description`, `<meta name=description>`, `twitter:description`, JSON-LD `description`, `dc.description` |
| `author` | `<meta name=author>`, `dc.creator`, JSON-LD `author` (string, `{name}`, array joined `, `), `article:author` unless a URL |
| `published` | `article:published_time`, JSON-LD `datePublished`, `date` / `dc.date` / `dcterms.created` / `pubdate` (raw string) |
| `language` | `<html lang>`, `http-equiv=content-language`, `og:locale`, JSON-LD `inLanguage` |
| `canonical_url` | `<link rel=canonical>`, `og:url`, JSON-LD `url` |
| `site_name` | `og:site_name`, `application-name`, JSON-LD `publisher` name |
| `image` | `og:image` (`:url`, `:secure_url`), `twitter:image`, JSON-LD `image` (string, `{url}`, array) |

`<meta>` keys come from `property`, `name` or `itemprop`, matched case-insensitively.
JSON-LD nodes are the top-level value, array members and `@graph` members; article-like
`@type`s (`Article`, `NewsArticle`, `BlogPosting`, ...) are consulted first.

Untrusted-input rules: values are whitespace-collapsed, control characters dropped,
capped at 2048 chars. URL fields keep only `http(s)` or scheme-less values; the latter
are resolved like links (below). JSON-LD: first 16 scripts, each at most 1 MiB, at most 256 nodes;
serde_json's 128-level recursion limit bounds nesting; invalid JSON is ignored.

## Relative URL Resolution

`html/urls.rs`. Applies to `Link.url`, `Image.src`, `metadata.canonical_url`, `metadata.image`.

- Base: `MarkkitBuilder::base_url` (CLI `--base-url`); `extract_url` / `extract_url_document`
  use the final response URL after redirects. The first `<base href>` resolves on top of it.
- Caller base must parse and be able to act as a base (`data:`, `javascript:` cannot), else
  ignored. Page `<base href>` accepted only when the result is `http(s)` (no `file:` rebasing
  by untrusted markup); a relative `<base>` without a caller base is ignored.
- Rewritten: scheme-less references only (`x.png`, `../a`, `/r`, `//cdn/x`, `?q`).
- Untouched, byte-for-byte: absolute URLs of any scheme (incl. `javascript:`, `data:`,
  `mailto:`), empty, fragment-only `#id`. No base → nothing changes.
- Resolver is in-crate (no `url` crate, so no ICU4X/IDNA stack in default or WASM builds):
  RFC 3986 section 5 plus WHATWG cleanups (tab/newline removal, `\` as `/` in special
  schemes, lowercase scheme/host, default ports dropped, IPv4 forms normalized, host
  percent-decoding, `%2e` dot segments, component percent-encoding). Only divergence:
  non-ASCII hosts stay Unicode instead of Punycode. Invalid host or port → reference kept
  unchanged. A differential test (`url` as dev-dependency) and proptests pin the behavior.

## Edge Cases

- Nested lists: supported via recursive `collect_list_items` with depth tracking
- Tables within tables: outer table parsed; inner table content may appear as text
- Inline SVG: stripped entirely (non-content element)
- URL schemes: links keep `http`, `https`, `mailto`, `tel`, `ftp` and relative URLs;
  images keep `http`, `https`, relative and raster `data:image/*`. Other schemes drop the
  link or image and keep its text (see [Threat Model](../security/threat-model.md) T1)
- Markdown-significant characters in text are escaped at render time (`<`, `*`, `[`, ...)
- Relative URLs: resolved only when a base is known, see Relative URL Resolution
- Character encoding: `String::from_utf8_lossy` for byte input; html5ever handles encoding within HTML
- Null bytes: replaced with U+FFFD by html5ever
- Unclosed/mismatched tags: html5ever auto-repairs per HTML5 spec
- Empty containers: all block-level containers with no content are elided
- HTML entities: decoded by html5ever before reaching parser
- Blocks inside inline formatting: after an unclosed `<strong>`, html5ever's adoption
  agency wraps following paragraphs in the formatting element; they render flattened
  onto one line inside the emphasis markers (known limitation, see `malformed` fixture)

## See also

- [IR Specification](../foundations/ir.md), the nodes HTML maps onto
- [Format Support](format-support.md), how HTML is detected among other formats
- [Threat Model](../security/threat-model.md), T1 injection and T2 nesting limits
