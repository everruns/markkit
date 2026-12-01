---
type: Subsystem Design
title: Document conversion service
description: Optional durable CPU and GPU conversion around Markkit IR with immutable tenant-scoped artifacts.
tags: [markkit, doclang, conversion, gpu]
---

# Document conversion service

The separate Rust workspace crate `markkit-converter` owns document conversion, never typed extraction. Markkit owns IR and
safe projection; producers are native parsers and pinned Granite Docling inference.
The API and CPU/GPU workers share a durable PostgreSQL queue and object storage.
Only the external vLLM model endpoint reserves GPU nodes. SQLite and filesystem
artifacts are a single-host dev mode; distributed deployments use PostgreSQL and
S3-compatible storage. API/queue/storage/worker code and preprocessing are Rust,
using Axum, SQLx, object_store, image and the library's optional Hayro `pdf-render`.
One executable exposes `api`, `cpu`, `gpu` roles and a private parsing helper.
There is no owned Python runtime. Ordinary Markkit and Everruns defaults do not
require this service; Docker/Kubernetes templates require explicit deployment.

The Rust helper runs parsing/rendering under a killable 100-second process
boundary, plus Markkit's cooperative limits. PNG/JPEG/TIFF/WebP preprocessing
applies EXIF orientation, white alpha flattening and all TIFF pages; other
animations fail. PDF rendering uses the shared decoded-stream/image preflight,
page/pixel limits and page-content-only policy. JBIG2/CCITT and other unbounded
codecs fail explicitly. The profile `markkit-ir-3/granite-v2/rust-1` distinguishes
this preprocessing from the earlier draft. Old ready artifacts remain readable;
pending jobs for other profiles/native revisions require resubmission. Total
assembled DocLang is capped at 8 MiB before final native parsing.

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
