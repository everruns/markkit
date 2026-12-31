#!/usr/bin/env python3
"""Compare Markkit with firecrawl/anydoc on the pinned AgentDocBench documents.

Development tool, not a CI gate. All converters run as fresh release processes
(one untimed warm-up, median of three timed runs; process spawn included for
both) and are scored by the unchanged upstream AgentDocBench scorer.

Two corpora:
- native: the 38 pinned documents as published (anydoc has no HTML reader, so
  HTML is reported as unsupported for it and left out of shared means);
- legacy: the DOCX/PPTX/XLSX documents re-saved by LibreOffice as DOC, RTF,
  ODT, PPT, ODP, XLS and ODS, scored against the same truth. Re-saving loses some
  fidelity; both converters read the identical bytes, so the comparison holds.

anydoc is built from crates.io at a pinned version (`cargo install --example
convert`), never fetched as a binary. `--blood DIR` adds Blood AnyDoc (a Wasm
port of anydoc) from a local checkout: its prebuilt zero-import Wasm runs under
Node through the checkout's `cli.mjs`; PDFs run twice, default (`raw`) and
`--layout auto` (`blood_auto`, PDF only). Requires LibreOffice (`soffice`) for the
legacy corpus and a prepared PR scope (`just bench-setup`); run it as `just bench anydoc`.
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
BLOOD_FORMATS = ANYDOC_FORMATS | {"xlsb"}
# Formats each tool reads; markkit reads everything in the corpus.
SUPPORTED = {"anydoc": ANYDOC_FORMATS, "blood": BLOOD_FORMATS, "blood_auto": {"pdf"}}


def build(args):
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "markkit-cli", "--bin", "mk"], cwd=ROOT, check=True)
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT))
    markkit = Path(meta["target_directory"]) / "release/mk"
    root = Path(meta["target_directory"]) / f"anydoc-{ANYDOC_VERSION}"
    anydoc = root / "bin/convert"
    if not anydoc.exists():
        subprocess.run(["cargo", "install", "--locked", "anydoc", "--version", f"={ANYDOC_VERSION}",
                        "--example", "convert", "--root", str(root)], check=True)
    tools = {"markkit": [str(markkit), "extract", "--file"], "anydoc": [str(anydoc)]}
    hashes = {"markkit_sha256": sha256(markkit.read_bytes()), "anydoc_sha256": sha256(anydoc.read_bytes())}
    if args.blood:
        cli, wasm = args.blood / "cli.mjs", args.blood / "docs/anydoc.wasm"
        tools["blood"] = ["node", str(cli)]
        tools["blood_auto"] = lambda path: ["node", str(cli), str(path), "--layout", "auto"]
        hashes["blood_wasm_sha256"] = sha256(wasm.read_bytes())
        hashes["blood_revision"] = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.blood,
                                                           text=True).strip()
    return tools, hashes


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
            argv = command(path) if callable(command) else [*command, str(path)]
            p = subprocess.run(argv, capture_output=True, text=True, timeout=TIMEOUT)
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
            if tool in SUPPORTED and row["format"] not in SUPPORTED[tool]:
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


def summary(results, tools=("markkit", "anydoc")):
    """Per-format means over documents anydoc supports, for every tool that reads the format."""
    by_format = {}
    for r in results:
        if r["anydoc"].get("unsupported") and not any(
                t in r and not r[t].get("unsupported") for t in tools if t != "markkit"):
            continue
        f = by_format.setdefault((r["corpus"], r["format"]), {"docs": 0, "both": [],
                                                              **{t: {"s": [], "ms": [], "err": 0} for t in tools}})
        f["docs"] += 1
        if "error" not in r["markkit"] and not r["anydoc"].get("unsupported") and "error" not in r["anydoc"]:
            f["both"].append((r["markkit"]["document_score"], r["anydoc"]["document_score"]))
        for t in tools:
            if r[t].get("unsupported"):
                continue
            f[t]["s"].append(r[t]["document_score"])
            if "median_ms" in r[t]:
                f[t]["ms"].append(r[t]["median_ms"])
            if "error" in r[t]:
                f[t]["err"] += 1
    rows = []
    for (corpus, fmt), f in sorted(by_format.items()):
        row = {"corpus": corpus, "format": fmt, "docs": f["docs"], "both_converted": len(f["both"]),
               "markkit_score_both": statistics.mean(a for a, _ in f["both"]) if f["both"] else None,
               "anydoc_score_both": statistics.mean(b for _, b in f["both"]) if f["both"] else None}
        for t in tools:
            row[f"{t}_score"] = statistics.mean(f[t]["s"]) if f[t]["s"] else None
            row[f"{t}_median_ms"] = statistics.median(f[t]["ms"]) if f[t]["ms"] else None
            row[f"{t}_errors"] = f[t]["err"] if f[t]["s"] else None
        rows.append(row)
    return rows


def markdown_report(rows, results, provenance, tools=("markkit", "anydoc")):
    names = " vs ".join(["Markkit", f"anydoc {ANYDOC_VERSION}"] + (["Blood AnyDoc"] if "blood" in tools else []))
    lines = [f"# {names}", "",
             f"Run {provenance['date']} on {provenance['platform']}; Markkit {provenance['markkit_revision'][:12]}"
             + (f", Blood AnyDoc {provenance['blood_revision'][:12]}" if "blood" in tools else "") + ".",
             "AgentDocBench document score (0 to 1, higher is better), mean per format over documents",
             "anydoc supports; median wall time per conversion including process start.",
             "`legacy` rows are the DOCX/PPTX/XLSX documents re-saved by LibreOffice.", "",
             "\"Both converted\" repeats the Markkit and anydoc means over documents neither failed on.", ""]
    if "blood" in tools:
        lines += ["`blood_auto` is Blood AnyDoc with `--layout auto` (PDF only). Blood runs as",
                  "`node cli.mjs`, so its times include Node start and Wasm compile.", ""]
    tools = list(tools)
    head = ["Corpus", "Format", "Docs"] + tools + ["Both converted (M / A)"] + [f"{t} ms" for t in tools] + \
        ["Errors (" + "/".join(tools) + ")"]
    lines += ["| " + " | ".join(head) + " |", "|---|---|" + "---:|" * (1 + len(tools)) + "---|" + "---:|" * len(tools) + "---|"]
    fmt = lambda v: "-" if v is None else f"{v:.3f}"  # noqa: E731
    ms = lambda v: "-" if v is None else f"{v:.1f}"  # noqa: E731
    for r in rows:
        cells = [r["corpus"], r["format"], str(r["docs"])] + [fmt(r[f"{t}_score"]) for t in tools] + \
            [f"{r['both_converted']}: {fmt(r['markkit_score_both'])} / {fmt(r['anydoc_score_both'])}"] + \
            [ms(r[f"{t}_median_ms"]) for t in tools] + \
            ["/".join("-" if r[f"{t}_errors"] is None else str(r[f"{t}_errors"]) for t in tools)]
        lines.append("| " + " | ".join(cells) + " |")
    unsupported = sorted({r["format"] for r in results if r["anydoc"].get("unsupported")})
    if unsupported:
        lines += ["", f"anydoc has no reader for: {', '.join(unsupported)}."]
    errors = [(r["id"], r["format"], t, r[t]["error"]) for r in results for t in tools
              if "error" in r.get(t, {})]
    if errors:
        lines += ["", "Conversion failures (scored 0):", ""]
        lines += [f"- {t} on {i} ({f}): {e}" for i, f, t, e in errors]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=ROOT / "target/bench/anydoc")
    parser.add_argument("--no-legacy", action="store_true", help="skip the LibreOffice-derived corpus")
    parser.add_argument("--blood", type=Path, help="Blood AnyDoc checkout to compare as well (needs node)")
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
    table = summary(results, list(tools))
    args.out.mkdir(parents=True, exist_ok=True)
    stem = args.out / (f"blood-anydoc-{provenance['date']}" if args.blood else f"anydoc-{provenance['date']}")
    for r in results:
        r.pop("path", None)
    stem.with_suffix(".json").write_text(json.dumps({"provenance": provenance, "summary": table, "documents": results},
                                                    indent=2, default=str) + "\n")
    report = markdown_report(table, results, provenance, list(tools))
    stem.with_suffix(".md").write_text(report)
    print(report)


if __name__ == "__main__":
    main()
