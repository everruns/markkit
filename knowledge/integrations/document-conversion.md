---
type: Subsystem Design
title: Document conversion service
description: Optional durable CPU and GPU conversion around Markkit IR with immutable tenant-scoped artifacts.
tags: [markkit, doclang, conversion, gpu]
---

# Document conversion service

The service owns document conversion, never typed extraction. Markkit owns IR and
safe projection; producers are native parsers and pinned Granite Docling inference.
The API and CPU/GPU workers share a durable PostgreSQL queue and object storage.
Only the model endpoint reserves GPU nodes. SQLite is a single-host dev mode.

Originals, rendered pages and raw predictions are immutable. Results publish through
a fenced pointer after all pages validate. Leases/heartbeats and per-page caching
allow retries without changing a previously published representation. Tenant scope
is mandatory even for service-authenticated reads; job identities include tenant
and producer configuration. Failure records exclude document text and parser stderr.

The deployment/qualification contract lives in
[`services/converter/README.md`](../../services/converter/README.md). Pins are
recorded, but GPU-host qualification remains required before enabling inference.
Fixed fine routing is intentional initially. Automatic fallback uses whole-document visual parsing for PDFs with textless pages; it does not yet mix producers per page.

See [IR](../foundations/ir.md) and [Security model](../security/security-model.md).
