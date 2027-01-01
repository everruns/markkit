# Markkit – Extract markdown from any format
# Run `just` to see available recipes

set dotenv-load := false

# Keep in lockstep with the okf-lint step in .github/workflows/ci.yml
okf_lint_version := "0.2.0"
okf_lint_max_line_length := "10000"

# Default recipe: list all available commands
default:
    @just --list

# ─── Build & Check ──────────────────────────────────────────

# Build the workspace
build:
    cargo build --workspace

# Build in release mode
build-release:
    cargo build --workspace --release

# Run all checks (format, lint, test, knowledge, scripts, examples)
check: fmt-check lint test check-okf test-scripts examples

# Format code
fmt:
    cargo fmt --all

# Check formatting without modifying
fmt-check:
    cargo fmt --all -- --check

# Lint with clippy
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# ─── Test ────────────────────────────────────────────────────

# Run all tests
test:
    cargo test --workspace

# Run tests with all features
test-all:
    cargo test --workspace --all-features

# Run a specific test
test-one name:
    cargo test --workspace -- {{name}}

# Run repository script tests (scripts/tests)
test-scripts:
    python3 -m unittest discover -s scripts/tests -p 'test_*.py'

# Regenerate schema/ir.schema.json from the IR types
schema:
    MARKKIT_UPDATE_SCHEMA=1 cargo test -p markkit --features json-schema --lib ir::tests::committed_schema_is_current

# Run every example (CI runs this too)
examples:
    bash scripts/run-examples.sh

# Build the WASM package and run its Node tests (needs wasm32 target + wasm-bindgen-cli)
wasm:
    bash scripts/install-wasm-bindgen.sh
    bash crates/markkit-wasm/scripts/build.sh release
    node --test crates/markkit-wasm/__test__/*.test.mjs

# ─── Run ─────────────────────────────────────────────────────

# Run the CLI with arguments
run *args:
    cargo run -p markkit-cli -- {{args}}

# Extract markdown from a URL
extract url:
    cargo run -p markkit-cli -- extract {{url}}

# Extract markdown from a file
extract-file path:
    cargo run -p markkit-cli -- extract --file {{path}}

# ─── Fuzzing (nightly + cargo-fuzz) ──────────────────────────

# Fuzz one target (html, document, docx_xml, xlsx_xml, ods_xml, xls_biff, render_ir)
fuzz target secs="60":
    cd crates/markkit && mkdir -p fuzz/corpus/{{target}} && cargo +nightly fuzz run -O {{target}} fuzz/corpus/{{target}} $(ls -d fuzz/seeds/{{target}} 2>/dev/null) -- -max_total_time={{secs}} -max_len=65536

# Build every fuzz target (no run)
fuzz-build:
    cd crates/markkit && cargo +nightly fuzz build -O

# ─── Benchmarks ──────────────────────────────────────────────
# One registry (scripts/bench.py), one entry point, one results folder:
#   just bench                 list suites
#   just bench SUITE [args]    run one; saves benchmarks/results/<suite>/<date>[-<machine>][-<label>].*
# --label NAME and --no-save are taken anywhere; every other arg goes to the harness.
# Catalog + latest runs: benchmarks/README.md; contract: knowledge/operations/performance-results.md.

# List suites, or run one (just bench native --iterations 100; just bench agentdocbench --anydoc --blood ../blood-anydoc)
bench suite="" *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "{{suite}}" ]; then python3 scripts/bench.py list; else python3 scripts/bench.py run {{suite}} {{args}}; fi

# Pinned scorer venv + verified Mira, then download/verify public corpora (PR slice; --scope dev|test for more)
bench-setup *args:
    python3 -m venv target/public-benchmarks/venv
    target/public-benchmarks/venv/bin/python -m pip install --require-hashes -r benchmarks/study/requirements.txt
    target/public-benchmarks/venv/bin/python benchmarks/study/install_mira.py
    target/public-benchmarks/venv/bin/python benchmarks/study/prepare.py {{args}}

# Re-render benchmarks/summary.{svg,png,md} from the latest committed agentdocbench + wasm_speed runs
bench-chart:
    python3 scripts/bench.py chart --png
    python3 scripts/bench.py catalog

# Refresh the suite catalog in benchmarks/README.md (CI checks it is current)
bench-catalog:
    python3 scripts/bench.py catalog

# List the samples of every Rust-hosted benchmark eval (native, html_renderer, extract, pdf, qa)
bench-cases:
    cargo build --locked --release -p markkit-eval
    target/public-benchmarks/bin/mira list --study-cmd target/release/markkit-eval

# Score the out-of-tree pdfc-ocr candidate against Tesseract and ocrs (ocr suite, label pdfc)
bench-ocr-pdfc tessdata="/usr/share/tesseract-ocr/5/tessdata" *args="":
    cargo build --release --locked --manifest-path scripts/ocr_candidates/pdfc_probe/Cargo.toml
    python3 scripts/prepare_ocr_models.py
    python3 scripts/bench.py run --label pdfc ocr --engines tesseract,ocrs --runs 3 \
        --command-engine 'pdfc-ocr=scripts/ocr_candidates/pdfc_probe/target/release/pdfc-probe {image} {{tessdata}}/{language}.traineddata' \
        --command-engine 'tesseract-cli=tesseract {image} - -l {language} --psm 3' {{args}}

# ─── Security & Audit ───────────────────────────────────────

# Run cargo-deny checks
deny:
    cargo deny check

# Run cargo-audit
audit:
    cargo audit

# Run cargo-vet
vet:
    cargo vet

# ─── Release ────────────────────────────────────────────────

# Pre-PR checklist
pre-pr: fmt lint test check-okf test-scripts examples deny
    @echo "All pre-PR checks passed"

# Check current version
version:
    @grep '^version' Cargo.toml | head -1 | cut -d'"' -f2

# Dry-run publish
publish-dry-run:
    cargo publish -p markkit --dry-run

# ─── Docs & Knowledge ───────────────────────────────────────

# okf-lint covers the OKF spec rules; check_okf.py covers bundle-local
# conventions it does not enforce (see knowledge/knowledge-contract.md).
# okf-lint is pinned in CI and skipped here when absent: just install-okf-lint
# Validate the knowledge/ OKF v0.2 bundle
check-okf:
    #!/usr/bin/env bash
    set -euo pipefail
    python3 scripts/check_okf.py knowledge
    if command -v okf-lint >/dev/null; then
        okf-lint knowledge --max-line-length {{ okf_lint_max_line_length }}
        echo "okf-lint {{ okf_lint_version }}: knowledge conforms to OKF v0.2"
    else
        echo "okf-lint not installed — skipping (just install-okf-lint)"
    fi

# Install the pinned upstream OKF spec linter
install-okf-lint:
    cargo install okf-lint --version {{ okf_lint_version }} --locked

# Build documentation
docs:
    cargo doc --workspace --no-deps --open

# Build documentation (no open)
docs-build:
    cargo doc --workspace --no-deps

# Fetch and verify optional OCR model assets (separate CC-BY-SA weights).
ocr-models *args:
    python3 scripts/prepare_ocr_models.py {{args}}

# Check (or with --write, regenerate) the OCR corpus against its manifest.
ocr-corpus *args:
    python3 scripts/ocr_corpus.py {{args}}
