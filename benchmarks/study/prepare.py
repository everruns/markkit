"""Prepare pinned WCXB and AgentDocBench inputs; evaluation stays offline.

`--legacy` also re-saves the AgentDocBench DOCX/PPTX/XLSX documents with
LibreOffice as DOC, RTF, ODT, PPT, ODP, XLS and ODS (the `legacy` corpus, scored
against the same truth). Re-saving loses some fidelity; every engine reads the
identical bytes, so comparisons hold. It is not part of the CI gate.
"""
import argparse
import gzip
import io
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

from common import CACHE, MAX_BYTES, PINS, ROOT, atomic_write, contract, fetch, parallel, safe_path, selected_wcxb, sha256


def prepare(scope, destination):
    destination = destination.resolve()
    assets = json.loads((ROOT / "agentdocbench-assets.json").read_text())
    files = {}

    def wcxb(row):
        base = f"https://raw.githubusercontent.com/Murrough-Foley/web-content-extraction-benchmark/{PINS['wcxb']}"
        name = f"wcxb/{row['split']}/{row['id']}"
        zipped = fetch(safe_path(destination, name + ".html.gz"), f"{base}/{row['split']}/html/{row['id']}.html.gz", row["html_sha1"], "git")
        with gzip.GzipFile(fileobj=io.BytesIO(zipped.read_bytes())) as stream:
            html = stream.read(MAX_BYTES + 1)
        if len(html) > MAX_BYTES:
            raise ValueError("decompressed HTML exceeds 50 MiB")
        atomic_write(safe_path(destination, name + ".html"), html)
        truth = fetch(safe_path(destination, name + ".json"), f"{base}/{row['split']}/ground-truth/{row['id']}.json", row["truth_sha1"], "git")
        return {"suite": "wcxb", "id": row["id"], "category": row["category"], "format": "html", "split": row["split"], "ocr": False,
                "full_text_reference": row["full_text_reference"],
                "file": name + ".html", "truth": name + ".json"}, {name + ".html": sha256(html), name + ".json": sha256(truth.read_bytes())}

    def agentdoc(row):
        name = "agentdocbench/" + row["file"]
        fetch(safe_path(destination, name), row["mirror_url"], row["sha256"])
        digests = {name: row["sha256"]}
        base = f"https://raw.githubusercontent.com/SylphxAI/anymd/{PINS['agentdocbench']}/bench/"
        sample = {"suite": "agentdocbench", "id": row["id"], "category": row["category"], "format": row["format"], "ocr": row["ocr"], "file": name}
        for field, source in [("truth", f"truth/{row['id']}.json"), ("reference", f"reference/{row['id']}.txt")]:
            if source not in assets:
                if field == "truth":
                    raise ValueError("document has no pinned ground truth")
                continue
            target = "agentdocbench/" + source
            path = fetch(safe_path(destination, target), base + source, assets[source], "git")
            sample[field] = target
            digests[target] = sha256(path.read_bytes())
        return sample, digests

    prepared = parallel(wcxb, selected_wcxb(scope))
    prepared += parallel(agentdoc, json.loads((ROOT / "agentdocbench-corpus.json").read_text())["docs"])
    samples = []
    for sample, hashes in prepared:
        samples.append(sample)
        files.update(hashes)
    manifest = {"scope": scope, "contract": contract(), "pins": PINS, "samples": samples, "files": files,
                "excluded_dev_test_duplicates": 139}
    path = destination / f"manifest-{scope}.json"
    atomic_write(path, (json.dumps(manifest, indent=2) + "\n").encode())
    return path


LEGACY = {"docx": ["doc", "rtf", "odt"], "pptx": ["ppt", "odp"], "xlsx": ["xls", "ods"]}


def prepare_legacy(manifest_path):
    """Write legacy/<stem>.<fmt> re-saves and legacy/manifest.json next to the prepared cache."""
    soffice = shutil.which("soffice") or shutil.which("libreoffice")
    if soffice is None:
        raise SystemExit("--legacy needs LibreOffice (soffice) on PATH")
    cache = manifest_path.parent
    manifest = json.loads(manifest_path.read_text())
    out = cache / "legacy"
    out.mkdir(parents=True, exist_ok=True)
    samples = []
    with tempfile.TemporaryDirectory() as profile:
        for row in manifest["samples"]:
            for target in LEGACY.get(row["format"], []) if row["suite"] == "agentdocbench" else []:
                src = safe_path(cache, row["file"])
                name = f"legacy/{src.stem}.{target}"
                if not safe_path(cache, name).exists():
                    subprocess.run([soffice, f"-env:UserInstallation=file://{profile}", "--headless", "--convert-to", target,
                                    "--outdir", str(out), str(src)], check=True, capture_output=True, timeout=300)
                samples.append({**row, "id": f"{row['id']}.{target}", "source_id": row["id"], "format": target,
                                "source_format": row["format"], "file": name, "corpus": "legacy"})
    path = out / "manifest.json"
    atomic_write(path, (json.dumps({"source_manifest": manifest_path.name, "samples": samples}, indent=2) + "\n").encode())
    return path


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--scope", choices=["pr", "dev", "test"], default="pr")
    parser.add_argument("--cache", type=Path, default=CACHE)
    parser.add_argument("--legacy", action="store_true", help="also build the LibreOffice legacy corpus")
    args = parser.parse_args()
    path = prepare(args.scope, args.cache)
    print(path)
    if args.legacy:
        print(prepare_legacy(path))
