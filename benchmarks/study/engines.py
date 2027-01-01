"""Engines compared by the Python-hosted benchmarks: one place to build, pin and invoke them.

Decisions:
- Markkit is always present (the release `mk`; the runner builds it). Other
  engines are optional targets, enabled by environment so CI's regression gate
  never depends on them: ANYDOC_BIN (firecrawl/anydoc `convert` example, built
  from crates.io at ANYDOC_VERSION, never a downloaded binary) and BLOOD_DIR (a
  local Blood AnyDoc checkout; its prebuilt zero-import Wasm runs under Node via
  `cli.mjs`). `blood_auto` is Blood with `--layout auto` (PDF only).
- Wasm engines (`wasm_speed`) run in one long-lived Node timer (wasm_timer.mjs):
  MARKKIT_WASM_OZ / MARKKIT_WASM_O3 (wasm-bindgen output dirs; the runner builds
  both profiles), BLOOD_DIR, and ANYDOC_WASM_DIR (@firecrawl/anydoc-wasm at
  ANYDOC_VERSION, installed from npm with scripts disabled).
  Target names match the process engines (blood, anydoc); every fixture is
  tried on every Wasm engine, as Blood's own harness does.
- SUPPORTED lists what each engine reads; unsupported cases are reported as
  not applicable, never as a zero, so they stay out of means.
"""
import json
import os
from pathlib import Path
import subprocess

from common import REPO, sha256

ANYDOC_VERSION = "0.2.5"
ANYDOC_FORMATS = {"pdf", "docx", "doc", "rtf", "odt", "pptx", "ppt", "odp", "xlsx", "xls", "ods", "csv", "epub"}
SUPPORTED = {"anydoc": ANYDOC_FORMATS, "blood": ANYDOC_FORMATS | {"xlsb"}, "blood_auto": {"pdf"}}
WASM_PROFILES = {"markkit_oz": "wasm-release", "markkit_o3": "release"}


def target_dir():
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=REPO))
    return Path(meta["target_directory"])


def build_markkit():
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "markkit-cli", "--bin", "mk"], cwd=REPO, check=True)
    return target_dir() / "release/mk"


def build_anydoc():
    root = target_dir() / f"anydoc-{ANYDOC_VERSION}"
    binary = root / "bin/convert"
    if not binary.exists():
        subprocess.run(["cargo", "install", "--locked", "anydoc", "--version", f"={ANYDOC_VERSION}",
                        "--example", "convert", "--root", str(root)], check=True)
    return binary


def build_markkit_wasm():
    """Build both Markkit Wasm profiles with every format; returns {engine: wasm-bindgen out dir}."""
    subprocess.run(["bash", "scripts/install-wasm-bindgen.sh"], cwd=REPO, check=True)
    target, out = target_dir(), {}
    for engine, profile in WASM_PROFILES.items():
        subprocess.run(["cargo", "build", "--locked", "-p", "markkit-wasm", "--features", "bench-all-formats",
                        "--target", "wasm32-unknown-unknown", "--profile", profile], cwd=REPO, check=True)
        out[engine] = target / f"wasm_speed/{engine}"
        subprocess.run(["wasm-bindgen", str(target / f"wasm32-unknown-unknown/{profile}/markkit_wasm.wasm"),
                        "--target", "web", "--out-dir", str(out[engine]), "--out-name", "markkit_wasm"],
                       cwd=REPO, check=True)
    return out


def install_anydoc_wasm():
    root = target_dir() / f"anydoc-wasm-{ANYDOC_VERSION}"
    package = root / "node_modules/@firecrawl/anydoc-wasm"
    if not (package / "anydoc_wasm_bg.wasm").exists():
        root.mkdir(parents=True, exist_ok=True)
        subprocess.run(["npm", "install", "--ignore-scripts", "--no-save", "--prefix", str(root),
                        f"@firecrawl/anydoc-wasm@{ANYDOC_VERSION}"], check=True)
    return package


def wasm_engines(env=os.environ):
    """name -> timer spec ("kind:DIR") for every enabled Wasm engine, Markkit first."""
    specs = {}
    for name, var in (("markkit_oz", "MARKKIT_WASM_OZ"), ("markkit_o3", "MARKKIT_WASM_O3")):
        if env.get(var):
            specs[name] = f"markkit:{env[var]}"
    if env.get("BLOOD_DIR"):
        specs["blood"] = f"blood:{env['BLOOD_DIR']}"
    if env.get("ANYDOC_WASM_DIR"):
        specs["anydoc"] = f"anydoc:{env['ANYDOC_WASM_DIR']}"
    return specs


def engines(env=os.environ):
    """name -> {"argv": callable(path) -> list, "provenance": dict} for every enabled engine."""
    result = {}
    markkit = Path(env.get("MARKKIT_BIN", REPO / "target/release/mk"))
    if markkit.is_file():
        result["markkit"] = {"argv": lambda p: [str(markkit), "extract", "--file", str(p)],
                             "provenance": {"binary_sha256": sha256(markkit.read_bytes())}}
    if env.get("ANYDOC_BIN"):
        anydoc = Path(env["ANYDOC_BIN"])
        result["anydoc"] = {"argv": lambda p: [str(anydoc), str(p)],
                            "provenance": {"version": ANYDOC_VERSION, "binary_sha256": sha256(anydoc.read_bytes())}}
    if env.get("BLOOD_DIR"):
        blood = Path(env["BLOOD_DIR"])
        cli, wasm = blood / "cli.mjs", blood / "docs/anydoc.wasm"
        revision = subprocess.run(["git", "rev-parse", "HEAD"], cwd=blood, capture_output=True, text=True).stdout.strip()
        provenance = {"revision": revision, "wasm_sha256": sha256(wasm.read_bytes())}
        result["blood"] = {"argv": lambda p: ["node", str(cli), str(p)], "provenance": provenance}
        result["blood_auto"] = {"argv": lambda p: ["node", str(cli), str(p), "--layout", "auto"], "provenance": provenance}
    return result


def supports(engine, fmt):
    return engine not in SUPPORTED or fmt in SUPPORTED[engine]
