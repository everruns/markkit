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


SUITES = (
    Suite("native", "speed", "Markkit only", "generated HTML/DOCX/XLSX cases (cases.rs)",
          "performance PRs, releases",
          (["cargo", "run", "-p", "markkit-bench", "--release", "--", "--save", "--output-dir", "{out}"],),
          (("bench-*.json", "json"), ("bench-*.md", "md")), machine=True),
    Suite("criterion", "speed", "Markkit only", "criterion micro-benches (crates/markkit/benches)",
          "local only, not saved", (["cargo", "bench", "-p", "markkit", "--bench", "extraction"],)),
    Suite("html-renderer", "speed", "Markkit tree vs auto (streaming) HTML renderer", "WCXB pages (public corpus)",
          "HTML renderer PRs",
          (["cargo", "run", "-p", "markkit-bench", "--release", "--bin", "html-renderer", "--",
            "--json", "{out}/report.json", "--md", "{out}/report.md", "target/public-benchmarks/wcxb"],),
          (("report.json", "json"), ("report.md", "md")), machine=True, needs="bench-setup"),
    Suite("public", "quality+speed", "Markkit vs committed baseline (CI gate)", "WCXB + AgentDocBench (PR slice)",
          "every PR in CI; save before releases",
          (["cargo", "build", "--locked", "--release", "-p", "markkit-cli"],
           [VENV_PY, "scripts/public_benchmarks/run.py", "--out", "{out}"]),
          (("summary.json", "json"), ("summary.md", "md")), needs="bench-setup",
          label_flags={"--scope=": ""}),
    Suite("extract", "quality", "Markkit default vs main_content", "10 authored web pages (mira markkit_extract)",
          "extraction PRs",
          (["mira", "run", "--study-bin", "markkit-eval", "markkit_extract", "--format", "json", "--out",
            "{out}/report.json"],), (("report.json", "json"),), needs="cargo install mira-cli"),
    Suite("pdf", "quality", "Markkit only", "20 authored PDF scenes (mira markkit_pdf)", "PDF PRs",
          (["mira", "run", "--study-bin", "markkit-eval", "markkit_pdf", "--format", "json", "--out",
            "{out}/report.json"],), (("report.json", "json"),), needs="cargo install mira-cli"),
    Suite("pdf-rtl", "quality", "Markkit only", "generated Arabic/Hebrew/Persian/Urdu PDFs", "RTL PRs",
          (["cargo", "build", "--release", "-p", "markkit-cli"],
           ["python3", "scripts/rtl_corpus.py", "generate", "{out}/corpus"],
           ["python3", "scripts/rtl_corpus.py", "score", "{out}/corpus", "target/release/mk"]),
          (("report.md", "md"),), stdout="report.md", needs="ReportLab, libfribidi, fonts-noto-core"),
    Suite("qa", "quality", "Markkit Markdown vs raw HTML as LLM context", "23 questions (mira markkit_qa)",
          "on request (paid)",
          (["mira", "run", "--study-bin", "markkit-eval", "markkit_qa", "--format", "json", "--out",
            "{out}/report.json"],), (("report.json", "json"),),
          needs="ANTHROPIC_API_KEY / OPENROUTER_API_KEY (doppler run --)"),
    Suite("ocr", "quality+speed", "Tesseract reference vs candidate OCR engines (adoption gate)",
          "pinned OCR corpus (eng, ukr, chi_sim)", "OCR PRs; CI runs tesseract only",
          (["python3", "scripts/ocr_verify.py", "--out", "{out}"],), (("summary.json", "json"),)),
    Suite("ocr-engines", "quality+speed", "Tesseract vs ocrs inside Markkit", "public scanned PDFs",
          "OCR PRs",
          ([VENV_PY, "scripts/compare_pdf_ocr.py", "--out", "{out}"],), (("summary.json", "json"),),
          needs="bench-setup, just ocr-models"),
    Suite("anydoc", "quality+speed", "Markkit vs firecrawl/anydoc (+ Blood AnyDoc with --blood DIR)",
          "AgentDocBench + LibreOffice legacy re-saves", "format PRs, releases",
          ([VENV_PY, "scripts/compare_anydoc.py", "--out", "{out}"],),
          (("*anydoc-*.json", "json"), ("*anydoc-*.md", "md")), needs="bench-setup",
          label_flags={"--blood": "blood"}),
    Suite("wasm-speed", "speed", "Markkit Wasm (Oz, O3) vs Blood AnyDoc vs @firecrawl/anydoc-wasm",
          "anydoc's hand-made fixtures (Blood's method)", "Wasm/perf PRs",
          (["bash", "scripts/install-wasm-bindgen.sh"],
           ["bash", "-c", "set -e; for p in wasm-release release; do "
            "cargo build --locked -p markkit-wasm --features bench-all-formats --target wasm32-unknown-unknown --profile $p; "
            "wasm-bindgen target/wasm32-unknown-unknown/$p/markkit_wasm.wasm --target web "
            "--out-dir target/blood-compare/mk-$p --out-name markkit_wasm; done"],
           ["node", "scripts/compare_blood_anydoc.mjs", "--markkit", "markkit_oz=target/blood-compare/mk-wasm-release",
            "--markkit", "markkit_o3=target/blood-compare/mk-release", "--json", "{out}/report.json", "{args}"]),
          (("report.json", "json"), ("report.tsv", "tsv")), stdout="report.tsv", machine=True,
          needs="--blood DIR --anydoc DIR (local checkouts)"),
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


def cmd_run(ns) -> int:
    suite = BY_NAME[ns.suite]
    args = [a for a in ns.args if a != "--"]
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
        saved = "saves" if s.collect else "no save"
        print(f"{s.name:<{width}}  {s.kind:<13}  {saved:<7}  {s.compares}")
    print("\njust bench SUITE [harness args]   # details: benchmarks/README.md")
    return 0


# ─── Summary chart ───────────────────────────────────────────────────────────

ENGINES = (("markkit", "Markkit", "#257de0"), ("anydoc", "anydoc", "#f47230"), ("blood", "Blood AnyDoc", "#00b894"))
FORMAT_ORDER = "pdf docx pptx xlsx csv epub doc rtf odt odp ods ppt xls xlsb html".split()


def geomean(values):
    values = [v for v in values if v and v > 0]
    return math.exp(sum(map(math.log, values)) / len(values)) if values else None


def chart_data(quality_path: Path, speed_path: Path | None) -> dict:
    quality = json.loads(quality_path.read_text())
    per_format: dict[str, dict] = {}
    for row in quality.get("summary", []):
        fmt = row["format"]
        slot = per_format.setdefault(fmt, {"docs": 0, "q": {}, "us": {}})
        slot["docs"] += row["docs"]
        for key, *_ in ENGINES:
            score = row.get(f"{key}_score")
            if score is not None:
                acc = slot["q"].setdefault(key, [0.0, 0])
                acc[0] += score * row["docs"]
                acc[1] += row["docs"]
    for slot in per_format.values():
        slot["q"] = {k: s / n for k, (s, n) in slot["q"].items() if n}
    speed_engine = {"markkit": "markkit_o3", "anydoc": "anydoc", "blood": "blood"}
    speed_meta = {}
    if speed_path:
        speed = json.loads(speed_path.read_text())
        by_fmt: dict[str, dict[str, list]] = {}
        for row in speed.get("rows", []):
            for key, source in speed_engine.items():
                if source in row.get("us", {}):
                    by_fmt.setdefault(row["format"], {}).setdefault(key, []).append(row["us"][source])
        for fmt, engines in by_fmt.items():
            slot = per_format.setdefault(fmt, {"docs": 0, "q": {}, "us": {}})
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
             f"Generated by `just bench-chart` from [`anydoc/{quality_name}`](results/anydoc/{quality_name}) and "
             f"[`wasm-speed/{speed_name}`](results/wasm-speed/{speed_name}).", "",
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
    quality = latest("anydoc", prefer="blood")
    speed = latest("wasm-speed")
    if not quality:
        print("no anydoc results to chart: run `just bench anydoc --blood DIR`", file=sys.stderr)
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
