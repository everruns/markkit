#!/usr/bin/env python3
"""Compare Markkit with firecrawl/anydoc on the pinned AgentDocBench documents.

Development tool, not a CI gate. Both converters run as fresh release processes
(one untimed warm-up, median of three timed runs; process spawn included for
both) and are scored by the unchanged upstream AgentDocBench scorer.

Two corpora:
- native: the 38 pinned documents as published (anydoc has no HTML reader, so
  HTML is reported as unsupported for it and left out of shared means);
- legacy: the DOCX/PPTX/XLSX documents re-saved by LibreOffice as DOC, RTF,
  ODT, PPT, ODP, XLS and ODS, scored against the same truth. Re-saving loses some
  fidelity; both converters read the identical bytes, so the comparison holds.

anydoc is built from crates.io at a pinned version (`cargo install --example
convert`), never fetched as a binary. Requires LibreOffice (`soffice`) for the
legacy corpus and a prepared PR scope (`just eval-public-prepare`).
"""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts/public_benchmarks"))
from common import CACHE, read_manifest, safe_path, sha256  # noqa: E402
import study  # noqa: E402

ANYDOC_VERSION = "0.2.5"
TIMEOUT = 120
LEGACY = {"docx": ["doc", "rtf", "odt"], "pptx": ["ppt", "odp"], "xlsx": ["xls", "ods"]}
ANYDOC_FORMATS = {"pdf", "docx", "doc", "rtf", "odt", "pptx", "ppt", "odp", "xlsx", "xls", "ods", "csv", "epub"}


def build(args):
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "markkit-cli", "--bin", "mk"], cwd=ROOT, check=True)
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT))
    markkit = Path(meta["target_directory"]) / "release/mk"
    root = Path(meta["target_directory"]) / f"anydoc-{ANYDOC_VERSION}"
    anydoc = root / "bin/convert"
    if not anydoc.exists():
        subprocess.run(["cargo", "install", "--locked", "anydoc", "--version", f"={ANYDOC_VERSION}",
                        "--example", "convert", "--root", str(root)], check=True)
    return {"markkit": [str(markkit), "extract", "--file"], "anydoc": [str(anydoc)]}, {
        "markkit_sha256": sha256(markkit.read_bytes()), "anydoc_sha256": sha256(anydoc.read_bytes())}


def legacy_variants(rows, out_dir):
    soffice = shutil.which("soffice") or shutil.which("libreoffice")
    if soffice is None:
        raise SystemExit("legacy corpus needs LibreOffice (soffice) on PATH")
    out_dir.mkdir(parents=True, exist_ok=True)
    variants = []
    with tempfile.TemporaryDirectory() as profile:
        for row in rows:
            for target in LEGACY.get(row["format"], []):
                src = safe_path(CACHE, row["file"])
                dest = out_dir / f"{src.stem}.{target}"
                if not dest.exists():
                    subprocess.run([soffice, f"-env:UserInstallation=file://{profile}", "--headless",
                                    "--convert-to", target, "--outdir", str(out_dir), str(src)],
                                   check=True, capture_output=True, timeout=300)
                variants.append({**row, "format": target, "source_format": row["format"], "path": dest})
    return variants


def convert(command, path):
    """Warm-up + three timed runs; output must be identical across runs."""
    output, times = None, []
    for i in range(4):
        start = time.perf_counter()
        try:
            p = subprocess.run([*command, str(path)], capture_output=True, text=True, timeout=TIMEOUT)
        except subprocess.TimeoutExpired:
            return {"error": "timeout"}
        elapsed = time.perf_counter() - start
        if p.returncode:
            return {"error": (p.stderr.strip().splitlines() or [f"exit {p.returncode}"])[-1][:200]}
        if output is not None and p.stdout != output:
            return {"error": "non-deterministic output"}
        output = p.stdout
        if i:
            times.append(elapsed * 1000)
    return {"markdown": output, "median_ms": statistics.median(times)}


def score(row, markdown):
    try:
        return study.values({**row, "suite": "agentdocbench"}, markdown, CACHE)
    except Exception as e:  # scorer rejects malformed tables etc.: a zero, recorded
        return {"document_score": 0.0, "scorer_error": str(e)[:200]}


def run_corpus(name, rows, tools):
    results = []
    for row in rows:
        path = row.get("path") or safe_path(CACHE, row["file"])
        entry = {"corpus": name, "id": row["id"], "category": row["category"], "format": row["format"],
                 "ocr": row["ocr"], "input_bytes": path.stat().st_size}
        for tool, command in tools.items():
            if tool == "anydoc" and row["format"] not in ANYDOC_FORMATS:
                entry[tool] = {"unsupported": True}
                continue
            r = convert(command, path)
            if "markdown" in r:
                r.update(score(row, r.pop("markdown")))
            else:
                r["document_score"] = 0.0
            entry[tool] = r
        print(f"{name:7} {row['id']:34} {row['format']:5} "
              + "  ".join(f"{t}={entry[t].get('document_score', '-') if not entry[t].get('unsupported') else 'n/a'}"
                          for t in tools), flush=True)
        results.append(entry)
    return results


def summary(results):
    """Per-format and overall means over documents both tools support."""
    by_format = {}
    for r in results:
        if r["anydoc"].get("unsupported"):
            continue
        f = by_format.setdefault((r["corpus"], r["format"]), {"docs": 0, "markkit": [], "anydoc": [],
                                                              "markkit_ms": [], "anydoc_ms": [],
                                                              "markkit_errors": 0, "anydoc_errors": 0,
                                                              "both": []})
        f["docs"] += 1
        if "error" not in r["markkit"] and "error" not in r["anydoc"]:
            f["both"].append((r["markkit"]["document_score"], r["anydoc"]["document_score"]))
        for t in ("markkit", "anydoc"):
            f[t].append(r[t]["document_score"])
            if "median_ms" in r[t]:
                f[f"{t}_ms"].append(r[t]["median_ms"])
            if "error" in r[t]:
                f[f"{t}_errors"] += 1
    rows = []
    for (corpus, fmt), f in sorted(by_format.items()):
        rows.append({"corpus": corpus, "format": fmt, "docs": f["docs"],
                     "markkit_score": statistics.mean(f["markkit"]), "anydoc_score": statistics.mean(f["anydoc"]),
                     "markkit_median_ms": statistics.median(f["markkit_ms"]) if f["markkit_ms"] else None,
                     "anydoc_median_ms": statistics.median(f["anydoc_ms"]) if f["anydoc_ms"] else None,
                     "markkit_errors": f["markkit_errors"], "anydoc_errors": f["anydoc_errors"],
                     "both_converted": len(f["both"]),
                     "markkit_score_both": statistics.mean(a for a, _ in f["both"]) if f["both"] else None,
                     "anydoc_score_both": statistics.mean(b for _, b in f["both"]) if f["both"] else None})
    return rows


def markdown_report(rows, results, provenance):
    lines = [f"# Markkit vs anydoc {ANYDOC_VERSION}", "",
             f"Run {provenance['date']} on {provenance['platform']}; Markkit {provenance['markkit_revision'][:12]}.",
             "AgentDocBench document score (0 to 1, higher is better), mean per format over documents",
             "both tools support; median wall time per conversion including process start.",
             "`legacy` rows are the DOCX/PPTX/XLSX documents re-saved by LibreOffice.", "",
             "\"Both converted\" repeats the means over documents neither tool failed on.", "",
             "| Corpus | Format | Docs | Markkit | anydoc | Both converted (M / A) | Markkit ms | anydoc ms | Errors (M/A) |",
             "|---|---|---:|---:|---:|---|---:|---:|---|"]
    fmt = lambda v: "-" if v is None else f"{v:.3f}"  # noqa: E731
    ms = lambda v: "-" if v is None else f"{v:.1f}"  # noqa: E731
    for r in rows:
        lines.append(f"| {r['corpus']} | {r['format']} | {r['docs']} | {fmt(r['markkit_score'])} | "
                     f"{fmt(r['anydoc_score'])} | {r['both_converted']}: {fmt(r['markkit_score_both'])} / "
                     f"{fmt(r['anydoc_score_both'])} | {ms(r['markkit_median_ms'])} | {ms(r['anydoc_median_ms'])} | "
                     f"{r['markkit_errors']}/{r['anydoc_errors']} |")
    unsupported = sorted({r["format"] for r in results if r["anydoc"].get("unsupported")})
    if unsupported:
        lines += ["", f"anydoc has no reader for: {', '.join(unsupported)} (left out of the table)."]
    errors = [(r["id"], r["format"], t, r[t]["error"]) for r in results for t in ("markkit", "anydoc")
              if "error" in r.get(t, {})]
    if errors:
        lines += ["", "Conversion failures (scored 0):", ""]
        lines += [f"- {t} on {i} ({f}): {e}" for i, f, t, e in errors]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=ROOT / "crates/markkit-eval/results")
    parser.add_argument("--no-legacy", action="store_true", help="skip the LibreOffice-derived corpus")
    args = parser.parse_args()
    manifest = read_manifest(CACHE / "manifest-pr.json")
    rows = [r for r in manifest["samples"] if r["suite"] == "agentdocbench"]
    tools, hashes = build(args)
    results = run_corpus("native", rows, tools)
    if not args.no_legacy:
        meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT))
        variants = legacy_variants(rows, Path(meta["target_directory"]) / "anydoc-compare/legacy")
        results += run_corpus("legacy", variants, tools)
    provenance = {"date": time.strftime("%Y-%m-%d"), "platform": f"{platform.system()} {platform.machine()}",
                  "markkit_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
                  "anydoc_version": ANYDOC_VERSION, "corpus_contract": manifest["contract"], **hashes,
                  "cpu_count": os.cpu_count()}
    table = summary(results)
    args.out.mkdir(parents=True, exist_ok=True)
    stem = args.out / f"anydoc-{provenance['date']}"
    for r in results:
        r.pop("path", None)
    stem.with_suffix(".json").write_text(json.dumps({"provenance": provenance, "summary": table, "documents": results},
                                                    indent=2, default=str) + "\n")
    report = markdown_report(table, results, provenance)
    stem.with_suffix(".md").write_text(report)
    print(report)


if __name__ == "__main__":
    main()
