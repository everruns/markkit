#!/usr/bin/env node
// In-process Wasm timer for the `wasm_speed` mira eval (study.py).
//
// Decisions:
// - Same batch method as markkit-eval's timing.rs, so native and Wasm speed
//   read the same way: one untimed calibration call, batch sized to ~20 ms
//   (1..=1000 calls), 2 warm-up + 11 timed batches, median per call.
//   Metric names match every other suite (time_ms, time_ms_min, time_ms_max,
//   timed_runs, batch_size).
// - Every module is initialised once per process; study.py keeps one timer
//   alive and sends one JSON request per line on stdin, reading one JSON reply
//   per line on stdout. File bytes are read outside the timed section.
// - Third-party Wasm is loaded from local paths given on the command line,
//   never fetched here. Blood's module has zero imports (checked).
// - Bytes in, Markdown string out, format hint given, for every engine.
//
// Usage: node wasm_timer.mjs name=kind:DIR ...   (kind: markkit | blood | anydoc)
// Request: {"engine": "markkit_o3", "path": "/abs/file.docx", "format": "docx"}
// Reply:   {"chars": N, "metrics": {...}} or {"error": "..."}
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

export const WARMUP = 2;
export const BATCHES = 11;
export const BATCH_TARGET_MS = 20;
export const MAX_BATCH = 1000;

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

export const batchSize = (oneCallMs) =>
  Math.min(MAX_BATCH, Math.max(1, Math.floor(BATCH_TARGET_MS / Math.max(oneCallMs, 1e-6))));
export const median = (a) => [...a].sort((x, y) => x - y)[Math.floor(a.length / 2)];

export function time(call) {
  let start = performance.now();
  call();
  const n = batchSize(performance.now() - start);
  const perCall = [];
  for (let i = 0; i < WARMUP + BATCHES; i++) {
    start = performance.now();
    for (let j = 0; j < n; j++) call();
    if (i >= WARMUP) perCall.push((performance.now() - start) / n);
  }
  return {
    time_ms: median(perCall),
    time_ms_min: Math.min(...perCall),
    time_ms_max: Math.max(...perCall),
    timed_runs: BATCHES,
    batch_size: n,
  };
}

async function load(kind, dir) {
  if (kind === "blood") {
    const wasm = readFileSync(join(dir, "docs/anydoc.wasm"));
    if (WebAssembly.Module.imports(new WebAssembly.Module(wasm)).length) throw new Error("Blood module has imports");
    const { initSync } = await import(pathToFileURL(join(dir, "index.mjs")).href);
    const blood = initSync(wasm);
    return { convert: (b, f) => blood.toMarkdownBytes(b, f), bytes: wasm.length };
  }
  if (kind === "anydoc") {
    const wasm = readFileSync(join(dir, "anydoc_wasm_bg.wasm"));
    const m = await import(pathToFileURL(join(dir, "anydoc_wasm.js")).href);
    m.initSync({ module: wasm });
    // As upstream's harness: anydoc reads xls/xlsb through its xlsx path.
    return { convert: (b, f) => m.toMarkdownBytes(b, f === "xls" || f === "xlsb" ? "xlsx" : f), bytes: wasm.length };
  }
  if (kind === "markkit") {
    const wasm = readFileSync(join(dir, "markkit_wasm_bg.wasm"));
    const m = await import(pathToFileURL(join(dir, "markkit_wasm.js")).href);
    m.initSync({ module: wasm });
    const mk = new m.Markkit({});
    return { convert: (b, f) => mk.extractBytes(b, MIME[f]), bytes: wasm.length };
  }
  throw new Error(`unknown engine kind ${kind}`);
}

export function measure(engine, bytes, format) {
  let markdown;
  try {
    markdown = engine.convert(bytes, format);
  } catch (e) {
    const kind = e instanceof WebAssembly.RuntimeError ? "trap: " : "";
    return { error: kind + String(e?.message ?? e).slice(0, 160) };
  }
  if (!markdown.trim()) return { error: "empty output" };
  return { chars: markdown.length, output_bytes: Buffer.byteLength(markdown), metrics: time(() => engine.convert(bytes, format)) };
}

async function main() {
  const engines = {};
  for (const spec of process.argv.slice(2)) {
    const [name, rest] = spec.split("=");
    const i = rest.indexOf(":");
    engines[name] = await load(rest.slice(0, i), rest.slice(i + 1));
  }
  const sizes = Object.fromEntries(Object.entries(engines).map(([k, e]) => [k, e.bytes]));
  process.stdout.write(JSON.stringify({ ready: true, node: process.version, wasm_bytes: sizes }) + "\n");
  for await (const line of createInterface({ input: process.stdin })) {
    let reply;
    try {
      const req = JSON.parse(line);
      const engine = engines[req.engine];
      reply = engine ? measure(engine, readFileSync(req.path), req.format) : { error: `engine ${req.engine} not loaded` };
    } catch (e) {
      reply = { error: String(e?.message ?? e).slice(0, 160) };
    }
    process.stdout.write(JSON.stringify(reply) + "\n");
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) await main();
