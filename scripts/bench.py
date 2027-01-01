#!/usr/bin/env python3
"""Markkit benchmarks: one registry, one runner, one results layout, one chart.

Usage:
  python3 scripts/bench.py list                      # every suite: kind, comparison, corpus, cost
  python3 scripts/bench.py run SUITE [--label L] [--no-save] [-- harness args]
  python3 scripts/bench.py chart [--png]              # benchmarks/summary.{svg,md}[,png] from latest results
  python3 scripts/bench.py catalog [--check]          # regenerate (or verify) benchmarks/README.md

Decisions:
- One registry (SUITES below) is the only list of benchmarks. `just bench`, the
  catalog in benchmarks/README.md and knowledge/operations/performance-results.md
  all come from it; a new benchmark is a new Suite entry, never a new ad hoc
  recipe or script output folder.
- Harnesses keep their own internals and write into a scratch dir under
  target/bench/; this runner copies their report into the one committed layout
  `benchmarks/results/<suite>/<YYYY-MM-DD>[-<moniker>][-<label>].<ext>` and adds a
  top-level `run` block to JSON reports (suite, date, command, git revision,
  dirty flag, machine). Speed suites carry the machine moniker in the name,
  since timings only compare on the same machine.
- One summary chart (`chart`): static SVG (+ PNG via the preinstalled Playwright
  when asked), quality index and time per format, read from the latest
  committed results. Static on purpose: one presentable image, not a dashboard.
- Standard library only; third-party harness deps stay in their own scripts.
"""
from __future__ import annotations

import argparse
import datetime as dt
import html
import json
import math
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "benchmarks" / "results"
SCRATCH = ROOT / "target" / "bench"
VENV_PY = "target/public-benchmarks/venv/bin/python"
CATALOG = ROOT / "benchmarks" / "README.md"
BEGIN, END = "<!-- bench-catalog:begin -->", "<!-- bench-catalog:end -->"


@dataclass(frozen=True)
class Suite:
    name: str
    kind: str  # speed | quality | quality+speed
    compares: str  # what is compared with what
    corpus: str
    cadence: str
    steps: tuple  # argv lists; {out} = scratch dir, {args} = passthrough args (last step if absent)
    collect: tuple = ()  # (glob in scratch dir, extension) pairs saved under benchmarks/results/<suite>/
    stdout: str | None = None  # file in scratch dir that receives the last step's stdout
    machine: bool = False  # timings: name the run after the machine
    needs: str = ""
    label_flags: dict = field(default_factory=dict)  # harness flag -> label (value-taking flags use "=")
    mira: str | None = None  # "<study>:<eval>": study is "python" (benchmarks/study/study.py) or "rust" (markkit-eval)
    headline: str = ""  # the score a summary and the chart lead with
    group_by: str = "format"
    columns: tuple = ()  # speed suites: extra per-case metrics in the Markdown table (first target's values)


SUITES = (
    Suite("native", "speed", "Markkit only", "generated HTML/DOCX/XLSX cases (native_cases.rs)",
          "performance PRs, releases", (), (), machine=True, mira="rust:native", headline="time_ms",
          group_by="category", columns=("input_bytes", "output_bytes", "throughput_mib_s", "allocations",
                                        "allocated_bytes", "peak_heap_bytes")),
    Suite("criterion", "speed", "Markkit only", "criterion micro-benches (crates/markkit/benches)",
          "local only, not saved", (["cargo", "bench", "-p", "markkit", "--bench", "extraction"],)),
    Suite("html_renderer", "speed", "Markkit tree vs auto (streaming) HTML renderer, + fcb (--fcb BIN)", "WCXB pages (public corpus)",
          "HTML renderer PRs", (), (), machine=True, needs="bench-setup", mira="rust:html_renderer",
          headline="time_ms", columns=("input_bytes", "same_markdown", "fast_path")),
    Suite("public", "quality+speed", "Markkit vs committed baseline (CI gate)", "WCXB + AgentDocBench (PR slice)",
          "every PR in CI; save before releases",
          (["cargo", "build", "--locked", "--release", "-p", "markkit-cli"],
           [VENV_PY, "benchmarks/study/run.py", "--out", "{out}"]),
          (("summary.json", "json"), ("summary.md", "md")), needs="bench-setup",
          label_flags={"--scope=": ""}),
    Suite("extract", "quality", "Markkit default vs main_content", "10 authored web pages",
          "extraction PRs", (), (), mira="rust:extract", headline="markkit_expectations", group_by="category"),
    Suite("pdf", "quality", "Markkit only", "20 authored PDF scenes", "PDF PRs", (), (), mira="rust:pdf",
          headline="text_fidelity", group_by="category"),
    Suite("pdf_rtl", "quality", "Markkit only", "generated Arabic/Hebrew/Persian/Urdu PDFs (rtl.py)", "RTL PRs",
          (), (), mira="python:pdf_rtl", headline="exact_lines", group_by="category",
          needs="ReportLab, libfribidi, fonts-noto-core"),
    Suite("qa", "quality", "Markkit Markdown vs raw HTML as LLM context", "23 questions", "on request (paid)",
          (), (), mira="rust:qa", headline="answer_correct", group_by="category",
          needs="ANTHROPIC_API_KEY / OPENROUTER_API_KEY (doppler run --)"),
    Suite("ocr", "quality+speed", "Tesseract reference vs candidate OCR engines (adoption gate)",
          "pinned OCR corpus (eng, ukr, chi_sim)", "OCR PRs; CI runs tesseract only",
          (["python3", "benchmarks/study/ocr.py", "--out", "{out}"],), (("summary.json", "json"),),
          needs="bench-setup (mira), tesseract; gate over the mira eval `ocr`"),
    Suite("ocr_engines", "quality+speed", "Tesseract vs ocrs inside Markkit", "AgentDocBench scanned PDFs",
          "OCR PRs", (), (), mira="python:ocr_engines", headline="document_score", group_by="category",
          needs="bench-setup, just ocr-models (--models DIR)"),
    Suite("wcxb", "quality+speed", "Markkit default vs main_content", "WCXB pages (public corpus, PR slice)",
          "extraction PRs", (), (), mira="python:wcxb", headline="f1", group_by="category", needs="bench-setup"),
    Suite("agentdocbench", "quality+speed",
          "Markkit, + anydoc (--anydoc), + Blood AnyDoc (--blood DIR); --legacy adds LibreOffice re-saves",
          "AgentDocBench documents (+ legacy DOC/RTF/ODT/PPT/ODP/XLS/ODS)", "format PRs, releases", (), (),
          mira="python:agentdocbench", headline="document_score", needs="bench-setup; --legacy needs soffice"),
    Suite("wasm_speed", "speed", "Markkit Wasm (Oz, O3), + Blood AnyDoc (--blood DIR), + anydoc Wasm (--anydoc)",
          "Blood AnyDoc's test fixtures + a 10,000-row CSV", "Wasm/perf PRs", (), (), machine=True,
          mira="python:wasm_speed", headline="time_ms", group_by="format",
          columns=("input_bytes",), needs="--blood DIR (Blood AnyDoc checkout for fixtures); node"),
)
BY_NAME = {s.name: s for s in SUITES}


def moniker() -> str:
    raw = f"{socket.gethostname().split('.')[0]}-{platform.system()}-{platform.machine()}".lower()
    clean = re.sub(r"[^a-z0-9._-]", "-", raw).lstrip(".")
    return clean or "unknown"


def git(*args: str) -> str:
    try:
        return subprocess.check_output(["git", *args], cwd=ROOT, text=True, stderr=subprocess.DEVNULL).strip()
    except (OSError, subprocess.CalledProcessError):
        return ""


def label_for(suite: Suite, args: list[str], explicit: str | None) -> str:
    if explicit is not None:
        return explicit
    parts = []
    for flag, value in suite.label_flags.items():
        if flag.endswith("="):
            key = flag[:-1]
            for i, a in enumerate(args):
                if a == key and i + 1 < len(args):
                    parts.append(args[i + 1])
                elif a.startswith(flag):
                    parts.append(a[len(flag):])
        elif flag in args:
            parts.append(value)
    return "-".join(p for p in parts if p)


def safe_component(text: str) -> str:
    out = re.sub(r"[^A-Za-z0-9._-]", "-", text).strip("-.")
    return out


def result_stem(suite: Suite, date: str, label: str, machine: str) -> str:
    parts = [date]
    if suite.machine:
        parts.append(machine)
    if label:
        parts.append(label)
    return "-".join(safe_component(p) for p in parts if safe_component(p))


def free_stem(directory: Path, stem: str, exts: list[str]) -> str:
    candidate, n = stem, 2
    while any((directory / f"{candidate}.{e}").exists() for e in exts):
        candidate, n = f"{stem}-{n}", n + 1
    return candidate


def expand(steps: tuple, out: Path, args: list[str]) -> list[list[str]]:
    has_args = any("{args}" in step for step in steps)
    result = []
    for i, step in enumerate(steps):
        argv = []
        for part in step:
            if part == "{args}":
                argv += args
            else:
                argv.append(part.replace("{out}", str(out)))
        if not has_args and i == len(steps) - 1:
            argv += args
        result.append(argv)
    return result


def run_block(suite: Suite, date: str, argv: list[list[str]], machine: str) -> dict:
    return {
        "suite": suite.name,
        "kind": suite.kind,
        "date": date,
        "command": [" ".join(a).replace(f"{ROOT}/", "") for a in argv],
        "git_revision": git("rev-parse", "HEAD"),
        "git_dirty": bool(git("status", "--porcelain", "--untracked-files=no")),
        "machine": {"moniker": machine, "os": platform.system(), "arch": platform.machine(),
                    "cpus": os.cpu_count(), "python": platform.python_version()},
    }


def collect(suite: Suite, scratch: Path, dest: Path, stem: str, run: dict) -> list[Path]:
    picked = []
    for pattern, ext in suite.collect:
        matches = sorted(scratch.glob(pattern))
        if matches:
            picked.append((matches[-1], ext))
    if not picked:
        return []
    dest.mkdir(parents=True, exist_ok=True)
    stem = free_stem(dest, stem, [ext for _, ext in picked])
    saved = []
    for src, ext in picked:
        target = dest / f"{stem}.{ext}"
        if ext == "json":
            data = json.loads(src.read_text())
            if isinstance(data, dict):
                data = {"run": run, **{k: v for k, v in data.items() if k != "run"}}
            target.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")
        else:
            shutil.copyfile(src, target)
        saved.append(target)
    return saved


STUDY_DIR = ROOT / "benchmarks" / "study"


def mira_bin() -> str:
    pinned = ROOT / "target" / "public-benchmarks" / "bin" / "mira"
    return str(pinned) if pinned.exists() else (shutil.which("mira") or "mira")


def engine_options(args: list[str]) -> tuple[list[str], dict, list[str]]:
    """Split our engine flags (--anydoc, --blood DIR, --legacy) from mira args.

    Returns (mira args, study env, label parts)."""
    rest, env, label = [], {}, []
    it = iter(args)
    for a in it:
        if a == "--anydoc":
            env["ANYDOC_BIN"] = "build"
            label.append("anydoc")
        elif a == "--blood":
            blood = Path(next(it, "")).expanduser().resolve()
            if not (blood / "cli.mjs").is_file():
                raise SystemExit(f"--blood {blood}: no cli.mjs (need a Blood AnyDoc checkout)")
            env["BLOOD_DIR"] = str(blood)
            label.append("blood")
        elif a == "--fcb":
            fcb = Path(next(it, "")).expanduser().resolve()
            if not fcb.is_file():
                raise SystemExit(f"--fcb {fcb}: not a file (need an fcb release binary)")
            env["MARKKIT_FCB_BIN"] = str(fcb)
            label.append("fcb")
        elif a == "--legacy":
            env["MARKKIT_LEGACY_MANIFEST"] = "build"
            label.append("legacy")
        elif a == "--models":
            env["MARKKIT_OCR_MODELS"] = str(Path(next(it, "")).expanduser().resolve())
        else:
            rest.append(a)
    return rest, env, label


def mira_command(suite: Suite, out: Path, args: list[str]) -> tuple[list[str], dict, str]:
    study, eval_name = suite.mira.split(":", 1)
    rest, extra, label = engine_options(args)
    env = dict(os.environ)
    if study == "python":
        sys.path.insert(0, str(STUDY_DIR))
        import engines  # noqa: PLC0415 (study helpers, standard library only)
        env["MARKKIT_BIN"] = str(engines.build_markkit())
        if eval_name == "wasm_speed":
            for engine, out_dir in engines.build_markkit_wasm().items():
                env["MARKKIT_WASM_" + engine.split("_")[1].upper()] = str(out_dir)
            if extra.pop("ANYDOC_BIN", None):
                env["ANYDOC_WASM_DIR"] = str(engines.install_anydoc_wasm())
        elif extra.pop("ANYDOC_BIN", None):
            env["ANYDOC_BIN"] = str(engines.build_anydoc())
        if eval_name == "ocr_engines":
            import ocr_engines  # noqa: PLC0415
            models = extra.pop("MARKKIT_OCR_MODELS", str(ROOT / "target" / "ocr-models"))
            env.update(MARKKIT_OCR_COMPARE="1", MARKKIT_OCR_MODELS=models,
                       MARKKIT_OCR_BIN=str(ocr_engines.build(models)))
        if eval_name == "pdf_rtl":
            corpus = SCRATCH / "pdf_rtl-corpus"
            subprocess.run([sys.executable, str(STUDY_DIR / "rtl.py"), "generate", str(corpus)], cwd=ROOT, check=True)
            env["MARKKIT_RTL_DIR"] = str(corpus)
        if extra.pop("MARKKIT_LEGACY_MANIFEST", None):
            import prepare  # noqa: PLC0415
            env["MARKKIT_LEGACY_MANIFEST"] = str(prepare.prepare_legacy(
                ROOT / "target" / "public-benchmarks" / "manifest-pr.json"))
        env.update(extra)
        venv = ROOT / VENV_PY
        python = str(venv.parent) if venv.exists() else str(Path(sys.executable).parent)
        env["PATH"] = python + os.pathsep + env.get("PATH", "")
        launch = ["--study-python", "benchmarks/study/study.py"]
    else:
        if set(extra) - ({"MARKKIT_FCB_BIN"} if eval_name == "html_renderer" else set()):
            raise SystemExit(f"{suite.name}: engine flags apply to Python-hosted suites only (html_renderer takes --fcb)")
        env.update(extra)
        # Release build: speed evals refuse debug timing, and one binary serves every Rust eval.
        build = ["cargo", "build", "--locked", "--release", "-p", "markkit-eval"]
        print("$", " ".join(build), flush=True)
        subprocess.run(build, cwd=ROOT, check=True)
        launch = ["--study-cmd", str(ROOT / "target" / "release" / "markkit-eval")]
    argv = [mira_bin(), "run", *launch, "--evals", eval_name, "--max-concurrent", "1", "--max-retries", "0",
            "--timeout", "600", "--group-by", suite.group_by, "--format", "json", "--out", str(out / "report.json"), *rest]
    return argv, env, "-".join(label)


def cmd_run(ns) -> int:
    suite = BY_NAME[ns.suite]
    args = [a for a in ns.args if a != "--"]
    if suite.mira:
        return run_mira_suite(suite, args, ns)
    date = dt.date.today().isoformat()
    machine = moniker()
    scratch = SCRATCH / suite.name / dt.datetime.now().strftime("%Y%m%dT%H%M%S")
    scratch.mkdir(parents=True, exist_ok=True)
    argv = expand(suite.steps, scratch, args)
    for i, step in enumerate(argv):
        print("$", " ".join(step), flush=True)
        if suite.stdout and i == len(argv) - 1:
            with open(scratch / suite.stdout, "w") as fh:
                proc = subprocess.run(step, cwd=ROOT, stdout=subprocess.PIPE, text=True)
                fh.write(proc.stdout)
                sys.stdout.write(proc.stdout)
        else:
            proc = subprocess.run(step, cwd=ROOT)
        if proc.returncode:
            print(f"bench {suite.name}: step failed ({proc.returncode}); scratch kept in {scratch}", file=sys.stderr)
            return proc.returncode
    if ns.no_save or not suite.collect:
        print(f"bench {suite.name}: not saved; scratch output in {scratch.relative_to(ROOT)}")
        return 0
    stem = result_stem(suite, date, label_for(suite, args, ns.label), machine)
    saved = collect(suite, scratch, RESULTS / suite.name, stem, run_block(suite, date, argv, machine))
    if not saved:
        print(f"bench {suite.name}: harness wrote no report in {scratch}", file=sys.stderr)
        return 1
    for path in saved:
        print("saved", path.relative_to(ROOT))
    return 0


def run_mira_suite(suite: Suite, args: list[str], ns) -> int:
    date, machine = dt.date.today().isoformat(), moniker()
    scratch = SCRATCH / suite.name / dt.datetime.now().strftime("%Y%m%dT%H%M%S")
    scratch.mkdir(parents=True, exist_ok=True)
    argv, env, label = mira_command(suite, scratch, args)
    print("$", " ".join(argv), flush=True)
    proc = subprocess.run(argv, cwd=ROOT, env=env)
    report = scratch / "report.json"
    if not report.exists():
        print(f"bench {suite.name}: mira wrote no report ({proc.returncode})", file=sys.stderr)
        return proc.returncode or 1
    data = json.loads(report.read_text())
    (scratch / "report.md").write_text(mira_markdown(suite, data))
    sys.stdout.write((scratch / "report.md").read_text())
    if ns.no_save:
        print(f"bench {suite.name}: not saved; scratch output in {scratch.relative_to(ROOT)}")
        return proc.returncode
    stem = result_stem(suite, date, ns.label if ns.label is not None else label, machine)
    saved = collect_mira(suite, scratch, RESULTS / suite.name, stem, run_block(suite, date, [argv], machine))
    for path in saved:
        print("saved", path.relative_to(ROOT))
    # mira exits non-zero when a Markkit case fails; the report is still saved, the run still fails.
    return proc.returncode


def collect_mira(suite: Suite, scratch: Path, dest: Path, stem: str, run: dict) -> list[Path]:
    dest.mkdir(parents=True, exist_ok=True)
    stem = free_stem(dest, stem, ["json", "md"])
    data = json.loads((scratch / "report.json").read_text())
    for case in data.get("cases", []):
        # The Markdown output of every case would make committed reports huge; scores and metrics stay.
        transcript = case.get("transcript") or {}
        if "final_response" in transcript:
            transcript["final_response_chars"] = len(transcript.pop("final_response") or "")
    # Provenance the subject repeats on every case (hashes, pins, platform) is kept once.
    metas = [(c.get("transcript") or {}).get("metadata") or {} for c in data.get("cases", [])]
    shared = {k: v for k, v in metas[0].items() if all(m.get(k) == v for m in metas)} if metas else {}
    for key in ("format", "category", "corpus", "engine"):
        shared.pop(key, None)
    engines_meta: dict[str, dict] = {}
    per_case = {"format", "category", "corpus", "engine", "unsupported"}
    for case, meta in zip(data.get("cases", []), metas):
        for key in shared:
            meta.pop(key, None)
        # Engine provenance (version, binary hash) is per target, not per case.
        engine = engines_meta.setdefault(case.get("target", ""), {})
        for key in [k for k in meta if k not in per_case]:
            engine[key] = meta.pop(key)
        transcript = case.get("transcript") or {}
        for key in ("usage", "iterations", "tool_calls_count"):  # LLM-only fields, always empty here
            transcript.pop(key, None)
    if any(engines_meta.values()):
        shared["engines"] = engines_meta
    data = {"run": run, "provenance": shared, **data}
    json_path, md_path = dest / f"{stem}.json", dest / f"{stem}.md"
    # One case per line: diffable, a fraction of the indented size.
    body = ",\n".join(json.dumps(c, ensure_ascii=False, sort_keys=True) for c in data.pop("cases", []))
    head = json.dumps(data, indent=2, ensure_ascii=False)[:-2]
    json_path.write_text(f'{head},\n  "cases": [\n{body}\n]\n}}\n' if body else json.dumps(data, indent=2) + "\n")
    md_path.write_text(mira_markdown(suite, json.loads(json_path.read_text())))
    return [json_path, md_path]


def mira_rows(data: dict) -> list[dict]:
    """Flatten a mira report into one row per case: eval, target, group keys, scores, metrics."""
    rows = []
    for case in data.get("cases", []):
        transcript = case.get("transcript") or {}
        meta = transcript.get("metadata") or {}
        scores = {s["scorer"]: s["value"] for s in case.get("scores", []) if not s.get("na")}
        na = {s["scorer"] for s in case.get("scores", []) if s.get("na")}
        rows.append({"eval": case.get("eval"), "target": case.get("target"), "sample": case.get("sample"),
                     "params": case.get("params") or {}, "format": meta.get("format", ""),
                     "category": meta.get("category", ""), "corpus": meta.get("corpus", ""),
                     "scores": scores, "na": na, "metrics": transcript.get("metrics") or {},
                     "error": transcript.get("error")})
    return rows


def mira_summary(suite: Suite, data: dict) -> list[dict]:
    """Per (group, target): cases, failures, mean headline score, median time_ms."""
    buckets: dict[tuple, list[dict]] = {}
    for row in mira_rows(data):
        mode = row["params"].get("mode")
        group = row.get(suite.group_by) or "-"
        if row["corpus"] == "legacy":
            group = f"{group} (legacy)"
        target = row["target"] + (f" [{mode}]" if mode else "")
        buckets.setdefault((group, target), []).append(row)
    out = []
    for (group, target), rows in sorted(buckets.items()):
        scored = [r for r in rows if suite.headline in r["scores"]]
        times = [r["metrics"]["time_ms"] for r in rows if "time_ms" in r["metrics"] and not r["error"]]
        out.append({"group": group, "target": target, "cases": len(rows), "scored": len(scored),
                    "failed": sum(1 for r in rows if r["error"]),
                    "score": sum(r["scores"][suite.headline] for r in scored) / len(scored) if scored else None,
                    "time_ms": sorted(times)[len(times) // 2] if times else None})
    return out


def fmt_time(ms: float | None) -> str:
    if ms is None:
        return "-"
    return f"{ms * 1e3:.1f} µs" if ms < 1 else f"{ms:.2f} ms"


def fmt_metric(name: str, value) -> str:
    if value is None:
        return "-"
    if name in ("same_markdown", "fast_path"):
        return "yes" if value else "no"
    if name.endswith("_bytes"):
        for unit, size in (("MiB", 1 << 20), ("KiB", 1 << 10)):
            if value >= size:
                return f"{value / size:.1f} {unit}"
        return f"{value:.0f} B"
    return f"{value:.1f}" if name.endswith("_s") else f"{value:.0f}"


def speed_markdown(suite: Suite, data: dict, lines: list[str]) -> str:
    """Speed suites: one row per case, median time per target, then the suite's extra metrics."""
    rows = mira_rows(data)
    targets = list(dict.fromkeys(r["target"] for r in rows))
    by_case: dict[str, dict[str, dict]] = {}
    for r in rows:
        by_case.setdefault(r["sample"], {})[r["target"]] = r
    ratio = len(targets) == 2
    head = ["Case", suite.group_by.capitalize()] + [f"{t}" for t in targets]
    head += [f"{targets[0]} / {targets[1]}"] if ratio else []
    head += [c.replace("_mib_s", " MiB/s").replace("_", " ") for c in suite.columns]
    lines += ["| " + " | ".join(head) + " |", "|---|---|" + "---:|" * (len(head) - 2)]
    for case, cells in by_case.items():
        first = next(iter(cells.values()))
        times = [cells.get(t, {}).get("metrics", {}).get("time_ms") if not cells.get(t, {}).get("error") else None
                 for t in targets]
        row = [case, first.get(suite.group_by) or "-"] + [fmt_time(t) for t in times]
        if ratio:
            row.append(f"{times[0] / times[1]:.2f}x" if all(times) else "-")
        metrics = cells.get(targets[0], first)["metrics"]
        row += [fmt_metric(c, metrics.get(c)) for c in suite.columns]
        lines.append("| " + " | ".join(row) + " |")
    totals = ["**geomean**", ""] + [fmt_time(geomean([c.get(t, {}).get("metrics", {}).get("time_ms")
                                                       for c in by_case.values()])) for t in targets]
    if ratio:
        a, b = (geomean([c.get(t, {}).get("metrics", {}).get("time_ms") for c in by_case.values()]) for t in targets)
        totals.append(f"{a / b:.2f}x" if a and b else "-")
    lines.append("| " + " | ".join(totals + [""] * len(suite.columns)) + " |")
    failures = [r for r in rows if r["error"]]
    if failures:
        lines += ["", "Failures:", ""]
        lines += [f"- {r['target']} on {r['sample']}: {str(r['error'])[:160]}" for r in failures]
    return "\n".join(lines) + "\n"


def mira_markdown(suite: Suite, data: dict) -> str:
    run = data.get("run", {})
    if suite.kind == "speed":
        lines = [f"# {suite.name}", "",
                 f"{suite.compares}. Corpus: {suite.corpus}. Mira eval `{suite.mira.split(':')[1]}`; "
                 "time = median per call over 11 timed batches after 2 warm-up batches (`time_ms`, lower is better).",
                 ""]
        if run:
            lines += [f"Run {run.get('date', '')}, Markkit {str(run.get('git_revision', ''))[:12]}"
                      f"{' (dirty)' if run.get('git_dirty') else ''}, {run.get('machine', {}).get('moniker', '')}.", ""]
        return speed_markdown(suite, data, lines)
    summary = mira_summary(suite, data)
    targets = sorted({r["target"] for r in summary})
    groups = sorted({r["group"] for r in summary}, key=lambda g: (g.endswith("(legacy)"), g))
    cell = {(r["group"], r["target"]): r for r in summary}
    lines = [f"# {suite.name}", "",
             f"{suite.compares}. Corpus: {suite.corpus}. Mira eval `{suite.mira.split(':')[1]}`; "
             f"headline score `{suite.headline}` (mean per {suite.group_by}, higher is better); "
             "time = median per document of the engine's timed runs (`time_ms`).", ""]
    if run:
        lines += [f"Run {run.get('date', '')}, Markkit {str(run.get('git_revision', ''))[:12]}"
                  f"{' (dirty)' if run.get('git_dirty') else ''}, {run.get('machine', {}).get('moniker', '')}.", ""]
    head = [suite.group_by.capitalize()] + [f"{t} score" for t in targets] + [f"{t} ms" for t in targets]
    lines += ["| " + " | ".join(head) + " |", "|---|" + "---:|" * (2 * len(targets))]
    for g in groups:
        scores, times = [], []
        for t in targets:
            r = cell.get((g, t))
            if not r or r["score"] is None:
                scores.append("n/a")
            else:
                scores.append(f"{r['score']:.3f}" + (f" ({r['failed']} failed)" if r["failed"] else ""))
            times.append(f"{r['time_ms']:.1f}" if r and r["time_ms"] is not None else "-")
        lines.append(f"| {g} | " + " | ".join(scores + times) + " |")
    counted = [r for r in mira_rows(data) if "lines_total" in r["metrics"]]
    if counted:  # pdf_rtl: line totals, as the known-answer set is usually quoted
        hits = sum(r["metrics"]["lines_exact"] for r in counted)
        total = sum(r["metrics"]["lines_total"] for r in counted)
        flagged = sum(1 for r in counted if r["metrics"].get("rtl_flagged"))
        lines += ["", f"Exact lines: **{hits:.0f}/{total:.0f}**; {flagged} of {len(counted)} files carry "
                  "`pdf_rtl_uncertain`."]
    failures = [r for r in mira_rows(data) if r["error"]]
    if failures:
        lines += ["", "Failures (scored 0):", ""]
        lines += [f"- {r['target']} on {r['sample']} ({r['format']}): {str(r['error'])[:160]}" for r in failures]
    return "\n".join(lines) + "\n"


def run_order(path: Path) -> tuple:
    """Date first; on one date an unlabelled run precedes labelled re-runs (`-2`, `-streaming`)."""
    stem = path.stem
    return (stem[:10], stem[10:] != "", stem[10:])


def latest(suite: str, ext: str = "json", prefer: str | None = None) -> Path | None:
    directory = RESULTS / suite
    files = sorted(directory.glob(f"*.{ext}"), key=run_order) if directory.is_dir() else []
    if prefer:
        preferred = [f for f in files if prefer in f.stem]
        files = preferred or files
    return files[-1] if files else None


def catalog_text() -> str:
    lines = ["| Suite | Kind | Compares | Corpus | When | Needs | Latest |",
             "|---|---|---|---|---|---|---|"]
    for s in SUITES:
        files = sorted((RESULTS / s.name).glob("*.*"), key=run_order) if (RESULTS / s.name).is_dir() else []
        newest = files[-1].stem if files else ""
        newest_files = sorted((f for f in files if f.stem == newest), key=lambda f: f.suffix != ".md")
        link = f"[{newest_files[0].name}](results/{s.name}/{newest_files[0].name})" if newest_files else "not saved"
        lines.append(f"| `{s.name}` | {s.kind} | {s.compares} | {s.corpus} | {s.cadence} | {s.needs or '-'} | {link} |")
    return "\n".join(lines)


def cmd_catalog(ns) -> int:
    text = CATALOG.read_text()
    head, rest = text.split(BEGIN, 1)
    _, tail = rest.split(END, 1)
    updated = f"{head}{BEGIN}\n{catalog_text()}\n{END}{tail}"
    if ns.check:
        if updated != text:
            print("benchmarks/README.md catalog is stale: run `just bench-catalog`", file=sys.stderr)
            return 1
        return 0
    CATALOG.write_text(updated)
    print("updated", CATALOG.relative_to(ROOT))
    return 0


def cmd_list(_ns) -> int:
    width = max(len(s.name) for s in SUITES)
    for s in SUITES:
        saved = "saves" if s.collect or s.mira else "no save"
        print(f"{s.name:<{width}}  {s.kind:<13}  {saved:<7}  {s.compares}")
    print("\njust bench SUITE [harness args]   # details: benchmarks/README.md")
    return 0


# ─── Summary chart ───────────────────────────────────────────────────────────

ENGINES = (("markkit", "Markkit", "#257de0"), ("anydoc", "anydoc", "#f47230"), ("blood", "Blood AnyDoc", "#00b894"))
FORMAT_ORDER = "pdf docx pptx xlsx csv epub doc rtf odt odp ods ppt xls xlsb html".split()


def geomean(values):
    values = [v for v in values if v and v > 0]
    return math.exp(sum(map(math.log, values)) / len(values)) if values else None


def quality_by_format(data: dict) -> dict[str, dict[str, float]]:
    """format -> engine -> mean document_score (native + legacy documents), from either report shape."""
    sums: dict[str, dict[str, list[float]]] = {}
    if "cases" in data:  # mira report (agentdocbench suite)
        for row in mira_rows(data):
            if "document_score" in row["scores"] and row["target"] in {k for k, *_ in ENGINES}:
                acc = sums.setdefault(row["format"], {}).setdefault(row["target"], [0.0, 0])
                acc[0] += row["scores"]["document_score"]
                acc[1] += 1
    else:  # pre-mira compare_anydoc report (summary rows)
        for row in data.get("summary", []):
            for key, *_ in ENGINES:
                score = row.get(f"{key}_score")
                if score is not None:
                    acc = sums.setdefault(row["format"], {}).setdefault(key, [0.0, 0])
                    acc[0] += score * row["docs"]
                    acc[1] += row["docs"]
    return {f: {k: s / n for k, (s, n) in engines.items() if n} for f, engines in sums.items()}


def chart_data(quality_path: Path, speed_path: Path | None) -> dict:
    quality = json.loads(quality_path.read_text())
    per_format: dict[str, dict] = {f: {"q": q, "us": {}} for f, q in quality_by_format(quality).items()}
    speed_engine = {"markkit": "markkit_o3", "anydoc": "anydoc", "blood": "blood"}
    speed_meta = {}
    if speed_path:
        speed = json.loads(speed_path.read_text())
        by_fmt: dict[str, dict[str, list]] = {}
        if "cases" in speed:  # mira report (wasm_speed suite)
            for row in mira_rows(speed):
                key = {v: k for k, v in speed_engine.items()}.get(row["target"])
                if key and not row["error"] and "time_ms" in row["metrics"]:
                    by_fmt.setdefault(row["format"], {}).setdefault(key, []).append(row["metrics"]["time_ms"] * 1e3)
        for row in speed.get("rows", []):  # pre-mira compare_blood_anydoc report
            for key, source in speed_engine.items():
                if source in row.get("us", {}):
                    by_fmt.setdefault(row["format"], {}).setdefault(key, []).append(row["us"][source])
        for fmt, engines in by_fmt.items():
            slot = per_format.setdefault(fmt, {"q": {}, "us": {}})
            slot["us"] = {k: geomean(v) for k, v in engines.items()}
        speed_meta = speed.get("run", {}) or {"provenance": speed.get("provenance", {})}
    formats = sorted(per_format, key=lambda f: (FORMAT_ORDER.index(f) if f in FORMAT_ORDER else 99, f))
    return {"formats": [(f, per_format[f]) for f in formats],
            "quality_meta": quality.get("run") or {"provenance": quality.get("provenance", {})},
            "speed_meta": speed_meta}


def _panel(rows, kind: str, x_off: int, y_off: int) -> tuple[str, int]:
    bar, gap, label_w, width, top = 7, 2, 50, 420, 8
    group = 3 * bar + 2 * gap + 12
    height = top + len(rows) * group + 24
    plot = width - label_w - 58
    if kind == "q":
        lo, hi, ticks = 0.4, 1.0, [0.4, 0.6, 0.8, 1.0]
        pos = lambda v: label_w + (min(max(v, lo), hi) - lo) / (hi - lo) * plot  # noqa: E731
        fmt_tick = lambda t: f"{t:.1f}"  # noqa: E731
    else:
        lo, hi, ticks = 1, 10000, [1, 10, 100, 1000, 10000]
        pos = lambda v: label_w + math.log10(min(max(v, lo), hi)) / 4 * plot  # noqa: E731
        fmt_tick = lambda t: {1: "1", 10: "10", 100: "100", 1000: "1k", 10000: "10k"}[t]  # noqa: E731
    out = []
    for t in ticks:
        x = pos(t)
        out.append(f'<line x1="{x:.1f}" x2="{x:.1f}" y1="{top - 4}" y2="{height - 20}" stroke="#e6e6e6"/>')
        out.append(f'<text x="{x:.1f}" y="{height - 6}" class="ax" text-anchor="middle">{fmt_tick(t)}</text>')
    for i, (fmt, slot) in enumerate(rows):
        y0 = top + i * group
        out.append(f'<text x="{label_w - 8}" y="{y0 + bar * 1.5 + gap + 4}" class="cat" text-anchor="end">'
                   f'{html.escape(fmt.upper())}</text>')
        values = slot["q"] if kind == "q" else slot["us"]
        present = [values[k] for k, *_ in ENGINES if values.get(k) is not None]
        best = (max(present) if kind == "q" else min(present)) if present else None
        for j, (key, _name, color) in enumerate(ENGINES):
            y = y0 + j * (bar + gap)
            v = values.get(key)
            if v is None:
                out.append(f'<text x="{label_w + 2}" y="{y + bar - 0.5}" class="v">n/a</text>')
                continue
            x0 = pos(lo)
            x1 = max(pos(v), x0 + 2)
            out.append(f'<rect x="{x0:.1f}" y="{y}" width="{x1 - x0:.1f}" height="{bar}" rx="2" fill="{color}"/>')
            text = f"{v:.3f}" if kind == "q" else f"{v:,.0f}"
            cls = "v b" if v == best else "v"
            out.append(f'<text x="{x1 + 4:.1f}" y="{y + bar - 0.5}" class="{cls}">{text}</text>')
    return f'<svg x="{x_off}" y="{y_off}" width="{width}" height="{height}">{"".join(out)}</svg>', height


def render_svg(data: dict, quality_name: str, speed_name: str) -> str:
    rows = data["formats"]
    q_rows = [(f, s) for f, s in rows if s["q"]]
    s_rows = [(f, s) for f, s in rows if s["us"]]
    q_svg, q_h = _panel(q_rows, "q", 10, 96)
    s_svg, s_h = _panel(s_rows, "s", 436, 96)
    height = 96 + max(q_h, s_h) + 28
    legend = "".join(
        f'<rect x="{24 + i * 130}" y="56" width="10" height="10" rx="2" fill="{c}"/>'
        f'<text x="{40 + i * 130}" y="65" class="lg">{html.escape(n)}</text>' for i, (_k, n, c) in enumerate(ENGINES))
    rev = (data["quality_meta"].get("git_revision") or data["quality_meta"].get("provenance", {}).get("markkit_revision")
           or "")[:7]
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="880" height="{height}" viewBox="0 0 880 {height}">
<style>text{{font-family:Inter,-apple-system,"Segoe UI",Roboto,Helvetica,Arial,sans-serif;fill:#191919}}
.t{{font-size:18px;font-weight:650}} .h{{font-size:13px;font-weight:600}} .d{{font-size:11px;fill:#666}}
.cat{{font-size:11px;font-weight:500}} .ax{{font-size:10px;fill:#666}} .v{{font-size:9px;fill:#666}}
.b{{fill:#191919;font-weight:700}} .lg{{font-size:12px}}</style>
<rect width="880" height="{height}" fill="#fff"/>
<text x="24" y="26" class="t">Markkit vs anydoc vs Blood AnyDoc, per format</text>
{legend}
<text x="24" y="44" class="d">Quality run {html.escape(quality_name)} (Markkit {html.escape(rev)}) · speed run {html.escape(speed_name)} · benchmarks/results/</text>
<text x="24" y="88" class="h">Quality index (AgentDocBench document score, higher is better)</text>
<text x="450" y="88" class="h">Wasm time per conversion, µs, log scale (lower is better)</text>
{q_svg}
{s_svg}
<text x="24" y="{height - 10}" class="d">Speed is Markkit O3 (release profile) vs Blood (O3) and anydoc Wasm on anydoc's fixtures; geometric mean per format. Regenerate: just bench-chart</text>
</svg>
'''


def render_md(data: dict, quality_name: str, speed_name: str) -> str:
    lines = ["# Benchmark summary", "",
             f"Generated by `just bench-chart` from [`agentdocbench/{quality_name}`](results/agentdocbench/{quality_name}) and "
             f"[`wasm_speed/{speed_name}`](results/wasm_speed/{speed_name}).", "",
             "![Markkit vs anydoc vs Blood AnyDoc](summary.png)", "",
             "| Format | Markkit q | anydoc q | Blood q | Markkit µs | anydoc µs | Blood µs |",
             "|---|---:|---:|---:|---:|---:|---:|"]
    for fmt, slot in data["formats"]:
        q = [slot["q"].get(k) for k, *_ in ENGINES]
        s = [slot["us"].get(k) for k, *_ in ENGINES]
        cells = [f"{v:.3f}" if v is not None else "" for v in q] + [f"{v:,.0f}" if v is not None else "" for v in s]
        lines.append(f"| {fmt.upper()} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def svg_to_png(svg: Path, png: Path) -> bool:
    script = ("const {chromium}=require('playwright');(async()=>{const b=await chromium.launch();"
              "const p=await b.newPage({deviceScaleFactor:2});await p.goto(process.argv[1]);"
              "const e=await p.$('svg');await e.screenshot({path:process.argv[2]});await b.close()})()"
              ".catch(e=>{console.error(e);process.exit(1)})")
    proc = subprocess.run(["node", "-e", script, svg.resolve().as_uri(), str(png)], cwd=ROOT)
    return proc.returncode == 0


def cmd_chart(ns) -> int:
    quality = latest("agentdocbench", prefer="blood")
    speed = latest("wasm_speed")
    if not quality:
        print("no agentdocbench results to chart: run `just bench agentdocbench --anydoc --blood DIR --legacy`",
              file=sys.stderr)
        return 1
    data = chart_data(quality, speed)
    speed_name = speed.name if speed else "none"
    out = ROOT / "benchmarks"
    svg = out / "summary.svg"
    svg.write_text(render_svg(data, quality.name, speed_name))
    (out / "summary.md").write_text(render_md(data, quality.name, speed_name))
    print("wrote benchmarks/summary.svg, benchmarks/summary.md")
    if ns.png:
        if not svg_to_png(svg, out / "summary.png"):
            print("PNG render failed (needs node + playwright); SVG is current", file=sys.stderr)
            return 1
        print("wrote benchmarks/summary.png")
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list").set_defaults(fn=cmd_list)
    run = sub.add_parser("run", help="run SUITE; options before SUITE are ours, everything after goes to the harness")
    run.add_argument("--label", help="suffix for the saved result name")
    run.add_argument("--no-save", action="store_true", help="keep output in target/bench only")
    run.add_argument("suite", choices=sorted(BY_NAME))
    run.set_defaults(fn=cmd_run)
    chart = sub.add_parser("chart")
    chart.add_argument("--png", action="store_true", help="also render summary.png with Playwright")
    chart.set_defaults(fn=cmd_chart)
    cat = sub.add_parser("catalog")
    cat.add_argument("--check", action="store_true")
    cat.set_defaults(fn=cmd_catalog)
    argv = list(sys.argv[1:] if argv is None else argv)
    passthrough: list[str] = []
    if argv and argv[0] == "run":
        # Split at the suite name: our options before it, harness args after it.
        for i, a in enumerate(argv[1:], 1):
            if a in BY_NAME:
                argv, passthrough = argv[: i + 1], argv[i + 1:]
                break
        # --label / --no-save are ours wherever they appear (no harness uses them).
        rest: list[str] = []
        it = iter(passthrough)
        for a in it:
            if a == "--no-save":
                argv.insert(1, a)
            elif a == "--label":
                argv[1:1] = [a, next(it, "")]
            elif a.startswith("--label="):
                argv.insert(1, a)
            else:
                rest.append(a)
        passthrough = rest
    ns = parser.parse_args(argv)
    ns.args = passthrough
    return ns.fn(ns)


if __name__ == "__main__":
    sys.exit(main())
