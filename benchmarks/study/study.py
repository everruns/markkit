"""Markkit's Python mira study: document benchmarks on public corpora, any engine.

Evals (names are the `just bench` suite names):
- `wcxb`: main-content extraction from saved HTML (engines: markkit; axis `mode`).
- `agentdocbench`: text, reading order and tables across native documents and
  PDFs; with a prepared legacy corpus also the LibreOffice re-saves (sample tag
  `legacy`). Engines: markkit, plus anydoc / blood / blood_auto when enabled
  (engines.py).
- `wasm_speed`: per-call time of Wasm builds in one Node process
  (wasm_timer.mjs): Markkit Oz and O3, plus Blood AnyDoc and anydoc's Wasm when
  enabled. Samples: Blood's test fixtures (BLOOD_DIR/tests/<format>/) and a
  generated 10,000-row CSV.
- `ocr` (ocr.py): OCR engines × the pinned synthetic OCR corpus; CER, WER and
  reading order. ocr.py's `main` is its gate (baseline, candidates).
- `ocr_engines` (ocr_engines.py): Tesseract vs ocrs inside Markkit on the
  AgentDocBench scans, scored like `agentdocbench`, plus geometry validity.
- `pdf_rtl` (rtl.py): known-answer right-to-left PDFs, exact lines.

Decisions:
- Engines are mira targets, documents are samples, quality is scorers, time is
  transcript metrics: timing.py (median of 3 fresh processes after 1 warm-up)
  for CLI engines, the batch method (wasm_timer.mjs, same as markkit-eval's
  timing.rs) for in-process Wasm engines.
  Reports group by `format` or `category` with mira's --group-by.
- Scorers live in scoring.py (the corpus/scorer contract); this file can gain
  engines or evals without a rebaseline.
- An engine that cannot read a format gets N/A scores (left out of means); an
  engine that fails a document scores 0 there (a failure costs quality).
"""
from functools import lru_cache
import json
import os
from pathlib import Path
import subprocess
import sys
import threading

from common import CACHE, REPO, ROOT, read_manifest, safe_path
import engines as engine_registry
import ocr as ocr_eval_module
import ocr_engines
import rtl
from scoring import ADB_METRICS, WCXB_METRICS, values
import timing

sys.path.insert(0, str(ROOT / "vendor"))
import mira  # noqa: E402


def convert(argv, path):
    result = timing.run_process(argv)
    if "error" in result:
        return mira.transcript(error=result["error"], error_kind="subject")
    output = result["output"]
    metrics = {**result["metrics"], "input_bytes": float(path.stat().st_size), "output_bytes": float(len(output.encode()))}
    return mira.transcript(output, timing=mira.Timing(duration_ms=int(metrics["time_ms"])), metrics=metrics)


WASM_FORMATS = ("csv", "docx", "pptx", "xlsx", "odt", "odp", "ods", "epub", "rtf", "pdf", "doc", "ppt", "xls", "xlsb")
TIMER = ROOT / "wasm_timer.mjs"


class WasmTimer:
    """One long-lived Node process holding every Wasm engine; one JSON line per request."""

    def __init__(self, specs):
        self.specs, self.process, self.info, self.lock = specs, None, {}, threading.Lock()

    def measure(self, engine, path, fmt):
        with self.lock:
            if self.process is None:
                self.process = subprocess.Popen(["node", str(TIMER), *(f"{k}={v}" for k, v in self.specs.items())],
                                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                self.info = json.loads(self.process.stdout.readline() or "{}")
                if not self.info.get("ready"):
                    raise RuntimeError("wasm timer failed to start")
            self.process.stdin.write(json.dumps({"engine": engine, "path": str(path), "format": fmt}) + "\n")
            self.process.stdin.flush()
            return json.loads(self.process.stdout.readline())


def wasm_samples(env):
    """(id, path, format) for Blood's fixtures plus the generated CSV; ids are <format>/<file>."""
    rows = []
    if env.get("BLOOD_DIR"):
        tests = Path(env["BLOOD_DIR"]) / "tests"
        for fmt in WASM_FORMATS:
            folder = tests / fmt
            if folder.is_dir():
                rows += [(f"{fmt}/{f.name}", f, fmt) for f in sorted(folder.iterdir()) if f.is_file()]
    generated = CACHE / "wasm_speed/10000-rows.csv"
    if not generated.exists():
        generated.parent.mkdir(parents=True, exist_ok=True)
        generated.write_text("Name,Quantity,Location\n" + "Widget,123,London\n" * 10000)
    rows.append(("csv/10000-rows.csv", generated, "csv"))
    return rows


def wasm_speed_eval(env=os.environ):
    timer = WasmTimer(engine_registry.wasm_engines(env))

    def subject(sample, cx):
        path, fmt = Path(sample.metadata["path"]), sample.metadata["format"]
        meta = {"engine": cx.target, "format": fmt, "category": fmt}
        reply = timer.measure(cx.target, path, fmt)
        meta["wasm_bytes"] = timer.info.get("wasm_bytes", {}).get(cx.target)
        meta["node"] = timer.info.get("node")
        if "error" in reply:
            return mira.transcript(error=reply["error"], error_kind="subject", metadata=meta)
        metrics = {**reply["metrics"], "input_bytes": float(path.stat().st_size),
                   "output_bytes": float(reply["output_bytes"])}
        return mira.transcript("", timing=mira.Timing(duration_ms=int(metrics["time_ms"])), metrics=metrics,
                               metadata=meta)

    def succeeded(_sample, transcript):
        ok = transcript.error is None
        markkit = (transcript.metadata or {}).get("engine", "").startswith("markkit")
        # Empty output (a scanned PDF without OCR, which no Wasm build has) is not timed
        # but is not a Markkit failure; an exception or trap is.
        failed = not ok and markkit and transcript.error != "empty output"
        return mira.make_score("succeeded", 1.0 if ok else 0.0, not failed,
                               "converted" if ok else str(transcript.error))

    return mira.Eval(name="wasm_speed", subject=subject,
                     samples=[mira.Sample(sid, tags=[fmt], metadata={"path": str(path), "format": fmt,
                                                                      "category": fmt})
                              for sid, path, fmt in wasm_samples(env)],
                     targets=[mira.target(name) for name in timer.specs],
                     scorers=[mira.scorer("succeeded", succeeded)],
                     metadata={"timing": "inproc", "headline": "time_ms"})


def build_study(manifest_path, provenance, env=os.environ):
    """Register every eval whose inputs are present; evals needing a build or corpus are opt-in by env."""
    study = mira.Study("markkit-benchmarks", version="2")
    if engine_registry.wasm_engines(env):
        study.add(wasm_speed_eval(env))
    if env.get("MARKKIT_OCR_ENGINES") or json.loads(env.get("MARKKIT_OCR_COMMANDS", "{}")):
        study.add(ocr_eval_module.ocr_eval(mira, env))
    if env.get("MARKKIT_RTL_DIR") and env.get("MARKKIT_BIN"):
        study.add(rtl.rtl_eval(mira, env))
    if not manifest_path.exists():
        return study  # public corpora not prepared: only the opt-in evals above
    manifest = read_manifest(manifest_path)
    cache = manifest_path.parent
    enabled = engine_registry.engines(env)
    if "markkit" not in enabled:
        raise ValueError("build the Markkit CLI before running benchmarks (MARKKIT_BIN)")
    legacy_path = env.get("MARKKIT_LEGACY_MANIFEST")
    legacy = json.loads(Path(legacy_path).read_text())["samples"] if legacy_path else []

    @lru_cache(maxsize=64)
    def cached_values(row_json, markdown):
        return values(json.loads(row_json), markdown, cache)

    def unsupported(transcript):
        return bool((transcript.metadata or {}).get("unsupported"))

    def converted():
        def score(_sample, transcript):
            if unsupported(transcript):
                return mira.make_score("succeeded", 0, False, "engine does not read this format", na=True)
            ok = transcript.error is None
            # Only Markkit failing is a failed case (the CI gate); a compared engine
            # failing is a result, recorded as 0 with the reason.
            engine = (transcript.metadata or {}).get("engine", "markkit")
            passed = ok or engine != "markkit"
            return mira.make_score("succeeded", 1.0 if ok else 0.0, passed, "converted" if ok else str(transcript.error))
        return mira.scorer("succeeded", score)

    def scorer(name):
        def score(sample, transcript):
            if unsupported(transcript):
                return mira.make_score(name, 0, False, "engine does not read this format", na=True)
            if transcript.error:
                return mira.make_score(name, 0.0, True, "conversion failed: scored 0")
            row = sample.metadata["document"]
            value = cached_values(json.dumps(row, sort_keys=True), transcript.final_response).get(name)
            if value is None:
                return mira.make_score(name, 0, False, "metric not applicable", na=True)
            return mira.make_score(name, value, 0 <= value <= 1, "continuous quality; runner gates canonical baseline")
        return mira.scorer(name, score)

    def subject(sample, cx):
        row = sample.metadata["document"]
        engine = enabled[cx.target]
        meta = {**provenance, "engine": cx.target, **engine["provenance"], "corpus_contract": manifest["contract"],
                "scope": manifest["scope"], "format": row["format"], "category": row["category"],
                "corpus": row.get("corpus", "native")}
        if not engine_registry.supports(cx.target, row["format"]):
            return mira.transcript("", metadata={**meta, "unsupported": True})
        path = safe_path(cache, row["file"])
        argv = engine["argv"](path)
        mode = cx.param("mode", "default")
        if mode == "main_content":
            argv.append("--main-content")
        elif mode != "default":
            raise ValueError("unknown extraction mode")
        result = convert(argv, path)
        result.metadata = meta
        return result

    def samples(rows, suite):
        return [mira.Sample(row["id"], tags=[suite, row.get("corpus", "native"), row["category"],
                                             "ocr" if row["ocr"] else "no_ocr"],
                            metadata={"document": row, "category": row["category"], "format": row["format"],
                                      "ocr": row["ocr"], "corpus": row.get("corpus", "native")})
                for row in rows if row["suite"] == suite]

    study.add(mira.Eval(name="wcxb", subject=subject, samples=samples(manifest["samples"], "wcxb"),
                        targets=[mira.target("markkit")],
                        scorers=[converted()] + [scorer(n) for n in WCXB_METRICS],
                        axes=[mira.axis("mode", ["default", "main_content"])],
                        metadata={"timing": "process", "headline": "f1"}))
    study.add(mira.Eval(name="agentdocbench", subject=subject,
                        samples=samples(manifest["samples"] + legacy, "agentdocbench"),
                        targets=[mira.target(name) for name in enabled],
                        scorers=[converted()] + [scorer(n) for n in ADB_METRICS],
                        metadata={"timing": "process", "headline": "document_score"}))
    if ocr_engines.enabled(env):
        study.add(ocr_engines_eval(manifest, cache, scorer, converted, provenance, env))
    return study


def ocr_engines_eval(manifest, cache, scorer, converted, provenance, env):
    backends = ocr_engines.engines(env)

    def subject(sample, cx):
        row = sample.metadata["document"]
        meta = {**provenance, "engine": cx.target, "format": "pdf", "category": row["category"], "corpus": "native"}
        argv, process_env = backends[cx.target]
        path = safe_path(cache, row["file"])
        result = timing.run_process(argv(path), int(env.get("MARKKIT_OCR_TIMEOUT", "300")) + 30, env=process_env)
        if "error" in result:
            return mira.transcript(error=result["error"], error_kind="subject", metadata=meta)
        try:
            markdown, geometry = ocr_engines.parse(result["output"])
        except (ValueError, KeyError, AssertionError) as error:
            return mira.transcript(error=f"invalid OCR output: {type(error).__name__}: {error}"[:300],
                                   error_kind="subject", metadata=meta)
        metrics = {**result["metrics"], "ocr_words": float(geometry["words"]), "ocr_pages": float(geometry["pages"])}
        return mira.transcript(markdown, timing=mira.Timing(duration_ms=int(metrics["time_ms"])), metrics=metrics,
                               metadata=meta)

    def geometry_valid(_sample, transcript):
        ok = transcript.error is None
        return mira.make_score("geometry_valid", 1.0 if ok else 0.0, ok,
                               "OCR word boxes finite, non-empty, on page" if ok else str(transcript.error)[:200])

    rows = [r for r in manifest["samples"] if r["suite"] == "agentdocbench" and r["format"] == "pdf" and r["ocr"]]
    return mira.Eval(name="ocr_engines", subject=subject,
                     samples=[mira.Sample(r["id"], tags=["ocr", r["category"]],
                                          metadata={"document": r, "category": r["category"], "format": "pdf"})
                              for r in rows],
                     targets=[mira.target(b) for b in backends],
                     scorers=[converted(), mira.scorer("geometry_valid", geometry_valid)]
                     + [scorer(n) for n in ADB_METRICS],
                     metadata={"timing": "process", "headline": "document_score"})


if __name__ == "__main__":
    manifest = Path(os.environ.get("MARKKIT_PUBLIC_MANIFEST", CACHE / "manifest-pr.json")).resolve()
    if "MARKKIT_BIN" not in os.environ:
        os.environ["MARKKIT_BIN"] = str(REPO / "target/release/mk")
    provenance = json.loads(os.environ.get("MARKKIT_PUBLIC_PROVENANCE", "{}"))
    build_study(manifest, provenance).serve()
