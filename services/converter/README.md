# Document conversion service

`markkit-converter` is a separate Rust workspace crate (`crates/markkit-converter`).
Its API, durable queue workers, parsing bridge and page preprocessing are Rust.
Markkit is the document model and deterministic parser. This optional service
adds durable conversion jobs and Granite Docling visual parsing. Typed/schema
extraction is a separate downstream operation.

```text
platform → authenticated API → PostgreSQL queue
                                ├ CPU: Markkit + page rendering
                                └ GPU queue worker → pinned vLLM on GPU nodes
                         shared S3: source, pages, DocLang, IR, projection
```

The API, CPU workers, GPU queue workers and inference endpoint scale separately.
Only inference reserves a GPU. `k8s/deployments.yaml` is a deployment template,
not a production installation. Build both Dockerfiles, replace image names with
immutable image digests, configure the Secret, and qualify inference on the target
GPU/driver before enabling visual conversion. The template expects the NVIDIA
device plugin and nodes labeled `accelerator=nvidia` (or an adjusted selector).
Each queue deployment serves one visual model; isolate queue databases when
serving 500M and 2B concurrently. Nothing is deployed by this repo.

## Local CPU development

Build the Rust executable, then use a shared absolute SQLite path and storage directory:

```sh
cargo build --locked -p markkit-converter
export CONVERTER_DATABASE_URL=sqlite:///tmp/markkit-conversions.sqlite
export CONVERTER_STORAGE_ROOT=/tmp/markkit-conversions
export CONVERTER_TOKEN=local-development-only
target/debug/markkit-converter api
# Another terminal with the same environment:
target/debug/markkit-converter cpu
```

Build the service container from the repository root with
`docker build -f services/converter/Dockerfile --build-arg MARKKIT_REVISION=$(git rev-parse HEAD) -t markkit-converter:local .`.
Run that same image with `api`, `cpu` or `gpu` arguments; share database/object-store
settings between roles. Local SQLite/filesystem containers also need the same
writable `/data` volume and paths below `/data`, owned by UID 10001. This image
contains no Python runtime. The separately deployed upstream vLLM inference image
uses its own ML runtime; it does not own our API, jobs or storage.

The service is opt-in: ordinary Markkit library/CLI use and Everruns' default
native conversion do not start it or require PostgreSQL, S3 or a GPU. The Dockerfile
and Kubernetes manifests are explicit deployment templates, not an automatic
Compose/Helm installation.

`POST /v1/conversions` accepts `content_base64`, `file_name`, `mode`
(`native`, `visual`, `auto`), `model` (`500m`, `2b`) and optional `content_type`. Authenticated requests
require `Authorization: Bearer …` and `X-Everruns-Org`. Poll
`GET /v1/conversions/{id}`; cancel queued/running jobs with `DELETE` on that URL.
Completed output includes native IR, DocLang, canonical Markdown and structural
fragments. Page PNGs use `GET /v1/conversions/{id}/pages/{zero_based_page}`.
Job IDs include tenant, source digest, filename, profile and producer revision.
Do not expose this service directly to tenants. Apply deployment authentication,
request-rate/concurrency limits and ingress policy at the service boundary.

## Multi-node configuration

All roles share `CONVERTER_DATABASE_URL` (PostgreSQL), `CONVERTER_S3_BUCKET`,
optional `CONVERTER_S3_ENDPOINT`, and the deployment's AWS workload credentials.
SQLite/local artifacts are single-host development only. Run the API with
`CONVERTER_TOKEN`; Everruns uses the matching `DOCUMENT_CONVERTER_TOKEN` and
`DOCUMENT_CONVERTER_URL=http://document-converter:8090`. Set
`MARKKIT_REVISION` to the native build's Git SHA (or pass the Docker build argument of the same name) so upgrades get new job identities.

GPU workers additionally need `CONVERTER_VLM_URL` (OpenAI-compatible `/v1` base),
`CONVERTER_VLM_TOKEN`, `CONVERTER_SERVED_REVISION` and the corresponding
`GRANITE_500M_REVISION` or `GRANITE_2B_REVISION`. Use exactly the revisions in
`stack.lock.json`. The Kubernetes example serves 500M; 2B requires a separate
endpoint/worker configuration. Set Everruns `DOCUMENT_CONVERTER_MODEL=500m` and
`DOCUMENT_CONVERTER_PROFILE` to a deployment revision covering the native build,
model revision, preprocessing and serving image. Changing it creates a new view
on re-ingestion. Keep endpoints and credentials deployment-owned.

Automatic mode first tries native parsing; empty/unsupported PDFs, PDFs with textless pages and raster
images proceed through rendering and visual parsing. A nonempty native PDF keeps
its deterministic text and gets page previews. A PDF with a textless page routes through whole-document visual parsing in automatic mode; use `native` to retain deterministic extraction even for blank pages. Limits: 8 MiB input, 32 MiB
service output, 200 pages, 24 million rendered pixels per page; Everruns additionally
bounds a complete representation to 8 MiB. Oversized output fails explicitly.
Raster preprocessing applies EXIF orientation and white transparency flattening,
preserves TIFF pages, and rejects other animated images explicitly. PDF previews
render page content without annotations or form widgets using Rust Hayro, behind
`pdf-render`. Its decoded-stream preflight rejects unsupported/unbounded codecs
(including JBIG2 and CCITT), rather than bypassing resource limits. Rust `image`
handles PNG/JPEG/TIFF/WebP; other formats fail explicitly. Parsing/rendering run in
a killable Rust helper process with a 100-second hard deadline. The Rust producer
profile `markkit-ir-3/granite-v2/rust-1` gives changed preprocessing a new job identity;
old ready jobs remain readable, but pending jobs from another producer must be
resubmitted. Assembled model DocLang is also capped at 8 MiB.
Leases, heartbeats, bounded retry backoff, fenced completion and immutable per-page artifacts support
restart/retry; no partial result is marked ready. Original bytes remain available.
Raw per-page model output is retained beside the assembled representation.
Storage retention/garbage collection must cover orphaned and cancelled artifacts.

## Serving qualification

`stack.lock.json` pins the model commits, Transformers and vLLM. Images still need
target-host qualification; a version pin is not evidence of successful inference.
The 500M profile uses fixed `fine_route=true`, not adaptive routing. On a GPU host:

1. Build `Dockerfile.vllm`; start the exact model revision with the arguments in
   the deployment template and a private API key. Record image digest, CUDA,
   driver and GPU model with the qualification result.
2. Start the API, CPU and GPU workers against shared PostgreSQL/S3. Submit a real
   scanned page in visual mode; verify completion, valid DocLang, expected text,
   element/page/bounds mapping and the authorized page endpoint.
3. Restart a worker during a multi-page job; verify resumed pages and a single
   final immutable result. Verify tenant isolation, cancellation, truncated output,
   malformed XML and serving-revision mismatch failures.
4. Enable Everruns only after this passes. Preserve the host record with the
   deployment release. No GPU-host result is claimed by the CPU test suite.

Run `just test-converter` for the Rust HTTP/queue/native/image/PDF regression suite.
For a disposable PostgreSQL database, run
`TEST_CONVERTER_DATABASE_URL=postgres://... cargo test -p markkit-converter postgres_durable_queue_contract -- --ignored`.
CI explicitly runs that database contract with PostgreSQL 17.
Parser acceptance checks XML safety and selected structural invariants, not the
entire DocLang XSD/Schematron specification. Keep strict normative validation in
a separately qualified ingest policy when required.
