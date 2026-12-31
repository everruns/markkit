---
type: Subsystem Design
title: Retrieval Chunks
description: Structure-aware chunking of extractions into word-budgeted, content-addressed pieces for search and RAG, plus running header/footer removal for paged formats.
tags:
  - markkit
  - chunking
  - rag
  - limits
---

# Retrieval Chunks

## Overview

`MarkkitBuilder::chunk_words(n)` (CLI `--chunks N`, Python `chunk_words`,
Node/WASM `chunkWords`) adds `Extraction.chunks`: the document split into
pieces of at most `n` words for search indexes and RAG. `0` (default) is off;
values clamp to `1..=8192`. `markkit::chunk::chunk_document(&Document, n)`
chunks an IR directly. Code: `crates/markkit/src/chunk.rs`.

Modeled on Blood AnyDoc's structured API (paragraph/heading/table boundaries,
word budget, fingerprint IDs, repeated header removal); behaviour only, no code
taken. Differences: over-budget tables and lists are split instead of kept
whole, IDs drop the page so they survive pagination changes, and CJK text
counts per character.

## Chunk shape

| Field | Meaning |
|-------|---------|
| `id` | FNV-1a 64 of `text`, 16 hex digits; `-N` suffix for the N-th repeat of identical text |
| `index` | 0-based order |
| `page` | 1-based page/slide where the chunk starts (PDF, PPTX, PPT, ODP, ODT) |
| `headings` | heading path at chunk start, outermost first, plain text |
| `text` | Markdown, same renderer and escaping as `markdown` (S17 applies) |
| `words` | word count of `text` |
| `oversize` | a single atom exceeds the budget |
| `continued` | starts with a piece of a block split across chunks |

Optional fields are omitted from JSON when unset.

## Algorithm

1. Walk top-level IR blocks; each renders to Markdown on its own.
2. Boundaries: a heading opens a chunk (consecutive headings stay together and
   the path ends at the last one), thematic breaks, page changes.
3. Pack blocks greedily while the total stays within the budget.
4. A block over budget splits in the IR, never in rendered Markdown: tables by
   rows (header row repeated in each piece), lists by items (ordered numbering
   continues; an oversized item splits its blocks), code blocks by lines
   (re-fenced), quotes/footnotes/figures by child blocks, definition lists by
   items, paragraphs at word boundaries with emphasis and links re-wrapped
   around each piece. Each piece is rendered by the normal renderer, so chunk
   text keeps the output-safety escaping (S17): a split can not turn `#` or
   `1.` into structure or expose code-span markup as HTML. Only one heading,
   table row, code line, display-math block or inline atom (code span, math,
   image) over budget is kept whole as `oversize`.

Words count content, not markup: whitespace tokens of the plain text (text,
code, math, image alt; not URLs or Markdown markers) that contain a letter or
digit; each CJK ideograph or kana is one word, so unspaced scripts split.

IDs are content addressed: editing one section leaves the other IDs unchanged.
FNV is not collision resistant; pair IDs with the caller's document identity.

## Page provenance

Chunk pages come from `Source::page`. When chunking or header removal is on and
the format is paged, extraction records page provenance internally even without
`track_sources`; `parse_document` strips it again so its IR is unchanged.

## Running headers and footers

`remove_repeated_headers(true)` (renamed from `pdf_remove_repeated_headers`;
CLI `--remove-headers`) applies to:

- PDF: margin text repeated across pages (geometry pass, see
  [Format Support](format-support.md)).
- PPTX, PPT, ODP, ODT: a page's first or last top-level paragraph of at most 24
  words whose normalized text (lowercase, collapsed whitespace, digits as `#`)
  is first, or last, on at least two thirds of three or more pages. Up to three
  layers per edge peel (slide number under a footer). Headings never drop.

## Limits

- Chunk text counts toward `max_output_size` together with the Markdown: an
  extraction errors with `MaxOutputSize` rather than returning more than the cap
  (roughly halves the document size that fits when chunking).
- The deadline is checked per top-level block; each block render is bounded by
  the remaining output budget.
- Work is linear in blocks; splitting a block is linear in its size.

Threat model T2j, invariant S22.

## Tests

`crates/markkit/tests/chunks.rs`: boundaries, heading paths, packing, table /
list / code / paragraph splitting, CJK, stable IDs, clamping, JSON shape, output
cap shared with Markdown, giant tokens, 20k blocks, hostile Markdown invariants
and a proptest (budget, no raw HTML per chunk), split escaping, PPTX pages and
footer removal. CLI: `cli_integration::chunks_*`. Fuzzing: `render_ir` also
chunks every tree and runs the S17 oracle on each chunk.
