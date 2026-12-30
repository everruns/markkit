---
type: Threat Model
title: Security Model
description: Threat categories and security invariants summary for untrusted document input.
tags:
  - markkit
  - security
---

# Security Model

## Threat Model

Markkit processes untrusted input from the internet. Key threats:

### TM-INJ: Injection via extracted content
- **Mitigation**: All output is markdown text; no code execution
- **Mitigation**: Strip script/style/event handler content
- **Mitigation**: Metadata URL fields drop non-http(s) schemes; base resolution never rewrites absolute URLs and a page `<base>` must be http(s); see [Threat Model](threat-model.md) T1

### TM-DOS: Denial of service
- **Mitigation**: Input size limits
- **Mitigation**: Processing time limits
- **Mitigation**: Output size limits
- **Mitigation**: Nesting depth limits
- **Mitigation**: Table span layout bounded by a grid budget (spans dropped past it); see [Threat Model](threat-model.md) T2e
- **Mitigation**: JSON-LD metadata bounded (script count/size, node count, nesting) and main-content scoring linear and non-recursive; see [Threat Model](threat-model.md) T2f, T2g

### TM-SSRF: Server-side request forgery (URL fetching)
- **Mitigation**: Non-public addresses refused by default, after DNS resolution and on every redirect (opt in with `allow_private_networks`)
- **Mitigation**: http/https only, optional host allowlist, redirect limit, body bounded by `max_input_size`, fetch bounded by `timeout`
- **Residual**: an environment proxy resolves names itself; see [Threat Model](threat-model.md) T3

### TM-DOC: Malicious office documents and e-books (DOCX, ODT, EPUB, spreadsheets)
- **Mitigation**: Bounded ZIP decompression (entry count, per-entry and total size)
- **Mitigation**: Spreadsheet grid pre-scan / streaming (no dense-grid amplification)
- **Mitigation**: No macro execution, no formula evaluation, hidden sheets skipped by default
- **Compatibility**: ZIP entry-name decoding errors propagate; Unicode and legacy CP437 part names preserve bounded case-insensitive lookup
- See [Threat Model](threat-model.md) T6

### TM-TXT: Text, Markdown, CSV, notebook and email input
- **Mitigation**: Selected only by content type / extension, total decoding, control characters dropped
- **Mitigation**: CSV bounded by the sheet row/column caps while reading
- **Mitigation**: Markdown re-parsed into the IR; raw HTML never copied (HTML blocks go through the HTML parser)
- See [Threat Model](threat-model.md) T7

### TM-DCLG: Malicious DocLang documents
- **Mitigation**: Bounded XML tree (depth, node count, deadline); DTD/entities never expanded
- **Mitigation**: OTSL tables capped by sheet row/column limits; spans never allocate a grid
- **Mitigation**: Controls dropped; custom metadata, head and furniture never rendered; IRIs never fetched
- See [Threat Model](threat-model.md) T10

### TM-DOC: Malicious DOC documents
- **Mitigation**: Bounds-checked FIB, piece table, FKPs and styles; piece, page, style and field-depth caps; node and deadline budget
- **Mitigation**: Encrypted and pre-Word 97 files rejected; controls dropped; hidden text, pictures, objects and macros never rendered
- See [Threat Model](threat-model.md) T13

### TM-PPT: Malicious PPT documents
- **Mitigation**: Bounds-checked records, cycle-checked edit chain, nesting and record caps, node and deadline budget
- **Mitigation**: Encrypted files rejected; controls dropped; hidden slides, macros, pictures and objects never rendered
- See [Threat Model](threat-model.md) T12

### TM-RTF: Malicious RTF documents
- **Mitigation**: Group depth capped (rejects), parameters and skip counts clamped, node and deadline budget
- **Mitigation**: Controls dropped; hidden text, pictures, objects and unknown destinations never rendered
- See [Threat Model](threat-model.md) T11

### TM-PDF: Malicious PDFs
- **Mitigation**: Every stream decode-checked against size limits before parsing (object streams included); unverifiable filters refused; encrypted files measured after decryption with every candidate key
- **Mitigation**: Interpretation budget (form XObject reuse), form depth limit, page cap
- **Mitigation**: Link annotations never executed; only `http`/`https`/`mailto` URIs become links; annotation/outline walks bounded and cycle-safe (T8e)
- **Residual**: invisible text (OCR layers) is extracted; see [Threat Model](threat-model.md) T8

### TM-MEM: Memory exhaustion
- **Mitigation**: Streaming processing where possible
- **Mitigation**: Memory budgets for large documents

## Security Invariants

1. Extracted markdown never contains executable content
2. Resource limits cannot be bypassed
3. URL fetching respects network boundaries
4. Malformed input produces errors, never panics

## See also

- [Threat Model](threat-model.md), the detailed per-threat breakdown and test map
- [Testing Strategy](../operations/testing.md), security and property test categories
