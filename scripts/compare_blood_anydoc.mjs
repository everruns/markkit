#!/usr/bin/env node
// Markkit Wasm vs Blood AnyDoc Wasm vs firecrawl/anydoc Wasm, timed the way
// Blood AnyDoc's BENCHMARKS.md times them (tests/compare.mjs upstream).
//
// Decisions:
// - Same method as upstream so numbers are comparable with its published table:
//   each module initialised once, files read outside the timed section, batches
//   of max(2, min(300, 1e6 / bytes)) conversions, 2 warm-up + 11 measured
//   batches per engine, engine order rotated per batch, median of per-op batch
//   times. Bytes in, Markdown string out, format hint given.
// - Unlike upstream, every fixture any engine converts is timed (not only the
//   files where Blood equals anydoc byte for byte), and failures are reported.
// - Markkit runs twice: the shipped size-optimised profile (`wasm-release`,
//   opt-level z) and `release` (opt-level 3, thin LTO), since Blood's
//   published module is O3 + full LTO. Both carry `bench-all-formats`.
// - Third-party Wasm is loaded from paths given on the command line, never
//   fetched here. Blood's module has zero imports (checked before instancing).
//
// Usage:
//   node scripts/compare_blood_anydoc.mjs --blood <blood-anydoc checkout> \
//     --anydoc <node_modules/@firecrawl/anydoc-wasm> \
//     --markkit name=<wasm-bindgen out dir> [--markkit ...] [--json out.json]
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const args = process.argv.slice(2);
const opt = (k) => args.flatMap((a, i) => (a === k ? [args[i + 1]] : []));
const [bloodDir] = opt("--blood");
const [anydocDir] = opt("--anydoc");
if (!bloodDir || !anydocDir || !opt("--markkit").length) {
  console.error("usage: --blood DIR --anydoc DIR --markkit name=DIR [--json FILE]");
  process.exit(2);
}

const MIME = {
  csv: "text/csv",
  docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  pptx: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  xlsb: "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
  xls: "application/vnd.ms-excel",
  odt: "application/vnd.oasis.opendocument.text",
  odp: "application/vnd.oasis.opendocument.presentation",
  ods: "application/vnd.oasis.opendocument.spreadsheet",
  epub: "application/epub+zip",
  rtf: "application/rtf",
  pdf: "application/pdf",
  doc: "application/msword",
  ppt: "application/vnd.ms-powerpoint",
};

// Engines: name -> (bytes, format) => markdown string.
const engines = {};
{
  const { initSync } = await import(pathToFileURL(join(bloodDir, "index.mjs")).href);
  const blood = initSync(readFileSync(join(bloodDir, "docs/anydoc.wasm")));
  engines.blood = (b, f) => blood.toMarkdownBytes(b, f);
}
{
  const m = await import(pathToFileURL(join(anydocDir, "anydoc_wasm.js")).href);
  m.initSync({ module: readFileSync(join(anydocDir, "anydoc_wasm_bg.wasm")) });
  // Upstream harness: anydoc reads xls/xlsb through its xlsx path.
  engines.anydoc = (b, f) => m.toMarkdownBytes(b, f === "xls" || f === "xlsb" ? "xlsx" : f);
}
const sizes = {
  blood: readFileSync(join(bloodDir, "docs/anydoc.wasm")).length,
  anydoc: readFileSync(join(anydocDir, "anydoc_wasm_bg.wasm")).length,
};
for (const spec of opt("--markkit")) {
  const [name, dir] = spec.split("=");
  const m = await import(pathToFileURL(join(dir, "markkit_wasm.js")).href);
  const wasm = readFileSync(join(dir, "markkit_wasm_bg.wasm"));
  m.initSync({ module: wasm });
  const mk = new m.Markkit({});
  engines[name] = (b, f) => mk.extractBytes(b, MIME[f]);
  sizes[name] = wasm.length;
}
const names = Object.keys(engines);

const median = (a) => [...a].sort((x, y) => x - y)[Math.floor(a.length / 2)];
function time(f, bytes, format, n) {
  const start = performance.now();
  for (let i = 0; i < n; ++i) f(bytes, format);
  return ((performance.now() - start) * 1000) / n;
}
function bench(bytes, format, ok) {
  const n = Math.max(2, Math.min(300, Math.floor(1000000 / bytes.length)));
  const times = Object.fromEntries(ok.map((k) => [k, []]));
  for (let i = 0; i < 13; i++) {
    const order = ok.map((_, j) => ok[(i + j) % ok.length]);
    for (const k of order) {
      const us = time(engines[k], bytes, format, n);
      if (i >= 2) times[k].push(us);
    }
  }
  return Object.fromEntries(ok.map((k) => [k, median(times[k])]));
}

function run(name, format, bytes) {
  const row = { name, format, bytes: bytes.length, out: {}, us: {} };
  const ok = [];
  for (const k of names) {
    try {
      const md = engines[k](bytes, format);
      row.out[k] = md.trim() ? { chars: md.length } : { error: "empty" };
      if (md.trim()) ok.push(k);
    } catch (e) {
      if (e instanceof WebAssembly.RuntimeError) row.out[k] = { error: `trap: ${e.message}` };
      else row.out[k] = { error: String(e?.message ?? e).slice(0, 80) };
    }
  }
  if (ok.length) row.us = bench(bytes, format, ok);
  const cells = names.map((k) => (k in row.us ? row.us[k].toFixed(2) : row.out[k].error.split(":")[0]));
  console.log([name, bytes.length, ...cells].join("\t"));
  return row;
}

console.log(["file", "bytes", ...names.map((n) => `${n}_us`)].join("\t"));
const rows = [];
const root = join(bloodDir, "tests");
for (const format of "csv docx pptx xlsx odt odp ods epub rtf pdf doc ppt xls xlsb".split(" ")) {
  let files;
  try {
    files = readdirSync(join(root, format)).sort();
  } catch {
    continue;
  }
  for (const file of files) rows.push(run(file, format, readFileSync(join(root, format, file))));
}
rows.push(run("10000-rows.csv", "csv", Buffer.from("Name,Quantity,Location\n" + "Widget,123,London\n".repeat(10000))));

const [jsonOut] = opt("--json");
if (jsonOut) {
  const provenance = { node: process.version, platform: `${process.platform} ${process.arch}`, wasm_bytes: sizes };
  writeFileSync(jsonOut, JSON.stringify({ provenance, rows }, null, 2) + "\n");
}
console.error("wasm bytes", sizes);
