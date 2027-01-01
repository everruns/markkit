"""Markkit's Python mira study: document benchmarks on public corpora, any engine.

Evals (names are the `just bench` suite names):
- `wcxb`: main-content extraction from saved HTML (engines: markkit; axis `mode`).
- `agentdocbench`: text, reading order and tables across native documents and
  PDFs; with a prepared legacy corpus also the LibreOffice re-saves (sample tag
  `legacy`). Engines: markkit, plus anydoc / blood / blood_auto when enabled
  (engines.py).

Decisions:
- Engines are mira targets, documents are samples, quality is scorers, time is
  transcript metrics (timing.py: median of 3 fresh processes after 1 warm-up).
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
import sys

from common import CACHE, REPO, ROOT, read_manifest, safe_path
import engines as engine_registry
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


def build_study(manifest_path, provenance, env=os.environ):
    manifest = read_manifest(manifest_path)
    cache = manifest_path.parent
    enabled = engine_registry.engines(env)
    if "markkit" not in enabled:
        raise ValueError("build the Markkit CLI before running benchmarks (MARKKIT_BIN)")
    legacy_path = env.get("MARKKIT_LEGACY_MANIFEST")
    legacy = json.loads(Path(legacy_path).read_text())["samples"] if legacy_path else []
    study = mira.Study("markkit-benchmarks", version="2")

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
    return study


if __name__ == "__main__":
    manifest = Path(os.environ.get("MARKKIT_PUBLIC_MANIFEST", CACHE / "manifest-pr.json")).resolve()
    if "MARKKIT_BIN" not in os.environ:
        os.environ["MARKKIT_BIN"] = str(REPO / "target/release/mk")
    provenance = json.loads(os.environ.get("MARKKIT_PUBLIC_PROVENANCE", "{}"))
    build_study(manifest, provenance).serve()
