"""The `ocr_engines` mira eval: Tesseract vs ocrs inside Markkit on the pinned public scans.

Decisions:
- Same corpus, scorers and timing as `agentdocbench`, restricted to its
  image-only PDFs (the three pinned scans); the OCR backend is the target, so
  rendering, layout and Markdown are shared and only recognition differs.
- Enabled by MARKKIT_OCR_COMPARE=1 with MARKKIT_OCR_BIN (CLI built with
  pdf-ocr-ocrs) and MARKKIT_OCR_MODELS (pinned by scripts/ocr_models.json;
  the runner verifies them). ocrs runs with an empty PATH, so a pure-Rust
  backend cannot reach an external helper.
- Geometry is checked, not compared with ground truth (these scans have no
  word boxes): every OCR word box must be finite, non-empty and on its page;
  an invalid box makes the case fail (`geometry_valid`).
"""
import json
import math
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BACKENDS = ("tesseract", "ocrs")
THREAD_ENV = dict(OMP_THREAD_LIMIT="1", RTEN_NUM_THREADS="1", RAYON_NUM_THREADS="1")


def geometry(extraction):
    """Validate OCR layout geometry; raises AssertionError on an invalid box."""
    pages = extraction['layout']['pages']
    word_count = 0
    for page in pages:
        for index, span in enumerate(page['spans']):
            assert span['id'] == index and span['ocr']
            for word in span['words']:
                x0, y0, x1, y1 = word['bbox']
                assert all(math.isfinite(v) for v in word['bbox'])
                assert 0 <= x0 < x1 <= page['width'] + 0.01
                assert 0 <= y0 < y1 <= page['height'] + 0.01
                assert word['text'].strip()
                word_count += 1
    assert word_count
    return dict(pages=len(pages), words=word_count, valid=True, tables=extraction['stats']['tables'])


def verify_models(models):
    """Models must match scripts/ocr_models.json (size + SHA-256); returns the pins."""
    from common import sha256
    pins = json.loads((ROOT / "scripts/ocr_models.json").read_text())
    for model in pins["models"]:
        path = Path(models) / model["name"]
        if not path.is_file() or path.stat().st_size != model["size"] or sha256(path.read_bytes()) != model["sha256"]:
            raise SystemExit(f"OCR model {model['name']} missing or not the pinned file: run `just ocr-models`")
    return pins


def build(models):
    """Release CLI with both OCR backends; returns its path after checking the model pins."""
    import subprocess
    from engines import target_dir
    verify_models(models)
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "markkit-cli", "--bin", "mk",
                    "--features", "pdf-ocr-ocrs"], cwd=ROOT, check=True)
    return target_dir() / "release/mk"


def enabled(env=os.environ):
    return env.get("MARKKIT_OCR_COMPARE") == "1" and bool(env.get("MARKKIT_OCR_BIN"))


def engines(env=os.environ):
    """backend -> (argv builder, process env) for the OCR comparison."""
    binary = env["MARKKIT_OCR_BIN"]
    models = Path(env.get("MARKKIT_OCR_MODELS", ROOT / "target/ocr-models")).resolve()
    timeout = env.get("MARKKIT_OCR_TIMEOUT", "300")
    base = dict(os.environ, **THREAD_ENV)

    def argv(backend):
        def build(path):
            command = [binary, "extract", "--file", str(path), "--ocr", "--ocr-backend", backend,
                       "--ocr-language", "eng", "--timeout", timeout, "--json", "--layout"]
            if backend == "ocrs":
                command += ["--ocr-detection-model", str(models / "text-detection.onnx"),
                            "--ocr-recognition-model", str(models / "text-recognition.onnx")]
            return command
        return build

    return {b: (argv(b), dict(base, PATH="") if b == "ocrs" else base) for b in BACKENDS}


def parse(stdout):
    """CLI --json output -> (markdown, geometry metrics) or raises."""
    document = json.loads(stdout)
    return document["markdown"], geometry(document)
