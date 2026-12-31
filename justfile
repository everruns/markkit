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

# Run the benchmark harness and save JSON/Markdown results to crates/markkit-bench/results/
bench:
    cargo run -p markkit-bench --release -- --save

# Benchmark with more iterations for accuracy and save results
bench-accurate:
    cargo run -p markkit-bench --release -- --iterations 100 --warmup 10 --save

# Exploratory run, nothing saved (e.g. just bench-quick --category html)
bench-quick *args:
    cargo run -p markkit-bench --release -- {{args}}

# List benchmark cases
bench-list:
    cargo run -p markkit-bench --release -- --list

# Run criterion micro-benchmarks for the core crate
bench-criterion *args:
    cargo bench -p markkit --bench extraction {{args}}

# ─── Eval ────────────────────────────────────────────────────

# Evals run through the mira host CLI (cargo install mira-cli); markkit-eval is
# the study binary. Saved runs: crates/markkit-eval/results (mira.toml).
# See knowledge/operations/eval.md.

# List advertised evals, samples, scorers, and targets
eval-list:
    mira list --study-bin markkit-eval

# Run the extraction-quality eval. Extra mira flags pass through, e.g.
#   just eval --tag docs --format html --out report.html
eval *args:
    mira run --study-bin markkit-eval markkit_extract {{args}}

# PDF text/layout quality, including column and table reconstruction.
eval-pdf *args:
    mira run --study-bin markkit-eval markkit_pdf {{args}}

# Run the LLM QA eval (markkit markdown vs raw HTML as model context). Needs
# ANTHROPIC_API_KEY / OPENROUTER_API_KEY; unkeyed targets are skipped. Keys live
# in Doppler: doppler run -- just eval-llm
eval-llm *args:
    mira run --study-bin markkit-eval markkit_qa {{args}}

# Install pinned public-benchmark scorer dependencies and verified Mira (Linux x86_64).
eval-public-setup:
    python3 -m venv target/public-benchmarks/venv
    target/public-benchmarks/venv/bin/python -m pip install --require-hashes -r scripts/public_benchmarks/requirements.txt
    target/public-benchmarks/venv/bin/python scripts/public_benchmarks/install_mira.py

# Download and verify the fixed PR sample, or --scope dev / test. Evaluation is offline.
eval-public-prepare *args:
    target/public-benchmarks/venv/bin/python scripts/public_benchmarks/prepare.py {{args}}

# Release CLI, public quality scores, conversion timing and canonical regression gate.
eval-public *args:
    cargo build --locked --release -p markkit-cli
    target/public-benchmarks/venv/bin/python scripts/public_benchmarks/run.py {{args}}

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

# Repeated Tesseract vs ocrs comparisons on the existing pinned public scans.
eval-ocr *args:
    target/public-benchmarks/venv/bin/python scripts/compare_pdf_ocr.py {{args}}

# Right-to-left PDF known-answer set (Arabic/Hebrew/Persian/Urdu; needs ReportLab, libfribidi, fonts-noto-core).
eval-rtl dir="target/rtl-corpus":
    cargo build --release -p markkit-cli
    python3 scripts/rtl_corpus.py generate {{dir}}
    python3 scripts/rtl_corpus.py score {{dir}} target/release/mk

# Markkit vs firecrawl/anydoc (pinned, built from crates.io) on AgentDocBench + LibreOffice re-saves.
eval-anydoc *args:
    target/public-benchmarks/venv/bin/python scripts/compare_anydoc.py {{args}}

# Wasm speed vs Blood AnyDoc + @firecrawl/anydoc-wasm (local paths, nothing fetched), Blood's method.
# Add Blood to the quality run with: just eval-anydoc --blood BLOOD
bench-blood-anydoc blood anydoc *args:
    bash scripts/install-wasm-bindgen.sh
    for p in wasm-release release; do \
      cargo build --locked -p markkit-wasm --features bench-all-formats --target wasm32-unknown-unknown --profile $p && \
      wasm-bindgen target/wasm32-unknown-unknown/$p/markkit_wasm.wasm --target web --out-dir target/blood-compare/mk-$p --out-name markkit_wasm; \
    done
    node scripts/compare_blood_anydoc.mjs --blood {{blood}} --anydoc {{anydoc}} --markkit markkit_oz=target/blood-compare/mk-wasm-release --markkit markkit_o3=target/blood-compare/mk-release {{args}}

# OCR verification: pinned corpus + ground truth, CER/WER gates vs Tesseract (eng, ukr, chi_sim).
eval-ocr-verify *args:
    python3 scripts/ocr_verify.py {{args}}

# Check (or with --write, regenerate) the OCR corpus against its manifest.
ocr-corpus *args:
    python3 scripts/ocr_corpus.py {{args}}

# Score the out-of-tree pdfc-ocr candidate against Tesseract and ocrs.
eval-ocr-verify-pdfc tessdata="/usr/share/tesseract-ocr/5/tessdata" *args="":
    cargo build --release --locked --manifest-path scripts/ocr_candidates/pdfc_probe/Cargo.toml
    python3 scripts/prepare_ocr_models.py
    python3 scripts/ocr_verify.py --engines tesseract,ocrs --runs 3 \
        --command-engine 'pdfc-ocr=scripts/ocr_candidates/pdfc_probe/target/release/pdfc-probe {image} {{tessdata}}/{language}.traineddata' \
        --command-engine 'tesseract-cli=tesseract {image} - -l {language} --psm 3' {{args}}
