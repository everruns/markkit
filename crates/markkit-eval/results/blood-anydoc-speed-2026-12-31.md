# Wasm speed: Markkit vs Blood AnyDoc vs anydoc

Run 2026-12-31 with `just bench-blood-anydoc` (scripts/compare_blood_anydoc.mjs) on Node v22.24.0,
Linux x64, 4-vCPU Intel Xeon cloud VM; Markkit fa44130a3fc9 plus the reused inflate state of the PR that adds this run, Blood AnyDoc 9735f6c9e489
(prebuilt `docs/anydoc.wasm`), `@firecrawl/anydoc-wasm` 0.2.5. Method copied from Blood
AnyDoc's BENCHMARKS.md: warmed modules, bytes in and Markdown out with a format hint,
2 warm-up + 11 measured batches, median microseconds per conversion. Unlike upstream, every
fixture is timed, not only the ones where Blood equals anydoc byte for byte.

`markkit_oz` is the shipped `wasm-release` profile (opt-level z); `markkit_o3` is `release`
(opt-level 3, thin LTO), closer to Blood's O3 + full LTO build. Both add `bench-all-formats`
(PPTX, ODT/ODP, EPUB, RTF, DOC, PPT), which the published package leaves out.

Module size (bytes): blood 992,985, anydoc 6,698,015, markkit_oz 2,082,729, markkit_o3 2,790,550.

Speed only. This says nothing about output quality: see
[blood-anydoc-2026-12-31.md](blood-anydoc-2026-12-31.md) for AgentDocBench scores. Fixtures are
firecrawl/anydoc's small hand-made test files (MIT), mostly 0.5 to 20 KB, so fixed per-call
cost dominates.

Geometric mean over the 55 files all four convert: Blood 13.5 µs, Markkit O3 40.3 µs,
anydoc 95.7 µs, Markkit Oz 88.7 µs. On the 51 files the first run of the day could compare (Markkit e48c91a4176b, before the
performance PRs #149 and #151), Markkit O3 went from 54.0 to 45.8 µs and Oz from 115.2 to
100.8 µs, while Blood (15.5 / 15.4) and anydoc (108.4 / 108.1) held steady. PPTX/ODP also
gained from speaker notes being off by default since then. The four new files are the `.doc`
and `.xlsb` fixtures Markkit converts since #147.

| File | Bytes | Blood µs | anydoc µs | Markkit Oz µs | Markkit O3 µs |
|---|---:|---:|---:|---:|---:|
| handmade-quoted.csv | 66 | 4.12 | 96.75 | 7.75 | 3.03 |
| handmade-semicolon.csv | 30 | 2.67 | 92.34 | 5.67 | 2.08 |
| handmade-utf16.csv | 62 | 2.84 | 92.81 | 5.60 | 2.04 |
| sheet.csv | 210 | 3.77 | 116.09 | 10.12 | 4.18 |
| handmade-altpath.docx | 1,998 | 8.61 | 56.92 | 79.30 | 37.04 |
| handmade-blockstyle.docx | 1,549 | 20.46 | 79.56 | 134.97 | 54.61 |
| handmade-manyrefs.docx | 1,594 | 35.50 | 219.79 | 222.56 | 91.29 |
| handmade-math.docx | 1,569 | 19.51 | 61.12 | 117.88 | 52.19 |
| handmade-numbering.docx | 2,892 | 35.09 | 256.85 | 335.54 | 152.94 |
| handmade-ole.docx | 2,053 | 10.82 | 44.18 | 69.53 | 34.35 |
| handmade-outline.docx | 1,413 | 14.03 | 51.93 | 78.80 | 34.56 |
| handmade-rich.docx | 3,268 | 16.56 | 138.47 | 109.92 | 51.44 |
| handmade-strict.docx | 1,635 | 10.62 | 42.46 | 71.83 | 34.05 |
| handmade-tables.docx | 1,348 | 14.75 | 48.50 | 77.37 | 34.82 |
| text.docx | 10,159 | 112.97 | 1102.16 | 1166.56 | 595.77 |
| handmade-altpath.pptx | 1,643 | 14.00 | 39.05 | 71.26 | 35.37 |
| handmade-inherit.pptx | 3,535 | 22.60 | 122.34 | 113.08 | 53.66 |
| handmade-links.pptx | 2,508 | 24.23 | 73.08 | 128.48 | 61.12 |
| handmade-math.pptx | 2,681 | 29.67 | 93.76 | 147.40 | 68.32 |
| handmade-order.pptx | 2,376 | 22.05 | 65.71 | 110.63 | 52.88 |
| handmade-strict.pptx | 1,709 | 15.21 | 43.83 | 79.35 | 38.28 |
| pres.pptx | 15,734 | 78.12 | 854.96 | 501.24 | 263.17 |
| handmade-merged.xlsx | 1,686 | 17.10 | 52.00 | 81.80 | 36.62 |
| sheet.xlsx | 7,106 | 64.69 | 445.46 | 449.37 | 229.25 |
| handmade-blockstyle.odt | 859 | 6.57 | 37.14 | 60.73 | 28.54 |
| handmade-defaults.odt | 793 | 4.65 | 27.99 | 45.66 | 22.19 |
| handmade-lists.odt | 631 | 7.50 | 30.95 | 51.12 | 23.07 |
| handmade-manifestcomment.odt | 717 | 3.22 | 16.44 | 18.33 | 9.07 |
| handmade-math.odt | 1,494 | 8.54 | 46.30 | 70.95 | 32.88 |
| text.odt | 25,489 | 45.93 | 781.68 | 826.57 | 495.36 |
| pres.odp | 19,065 | 43.63 | 1158.33 | 1222.89 | 715.88 |
| handmade-durations.ods | 531 | 8.24 | 38.29 | 41.71 | 17.65 |
| handmade-gaps.ods | 561 | 48.10 | 107.84 | 86.12 | 40.43 |
| sheet.ods | 16,142 | 39.93 | 498.23 | 192.00 | 85.97 |
| book.epub | 6,167 | 45.41 | 291.38 | 478.05 | 203.88 |
| handmade-css-links.epub | 3,317 | 32.53 | 141.49 | 323.39 | 126.64 |
| handmade-features.epub | 1,957 | 26.48 | 111.38 | 273.98 | 105.92 |
| handmade-math.epub | 1,350 | 20.48 | 51.51 | 184.11 | 71.04 |
| handmade-bin.rtf | 1,392 | 6.75 | 57.93 | 51.78 | 23.30 |
| handmade-blockstyle.rtf | 436 | 2.71 | 20.11 | 20.20 | 9.27 |
| handmade-cocoa.rtf | 1,455 | 6.17 | 48.30 | 38.67 | 15.99 |
| handmade-math.rtf | 955 | 4.19 | 51.11 | 22.19 | 12.73 |
| handmade-merge.rtf | 475 | 2.68 | 24.50 | 27.82 | 10.98 |
| text.rtf | 20,136 | 75.26 | 841.21 | 526.38 | 223.98 |
| handmade-mixed.pdf | 1,067 | 5.66 | page 2 of 2 needs OCR | 80.73 | 28.37 |
| handmade-scanned.pdf | 1,046 | Invalid document or size limit | all 2 pages need OCR | empty | empty |
| text.pdf | 90,060 | 223.47 | 9854.04 | 5832.84 | 2537.95 |
| handmade-blockstyle.doc | 9,728 | 1.58 | 18.07 | 13.20 | 6.34 |
| handmade-cyrillic.doc | 5,632 | 1.46 | 12.64 | 10.12 | 4.26 |
| handmade-shiftjis.doc | 5,632 | 1.55 | 10.49 | 8.88 | 3.74 |
| text.doc | 20,480 | 9.44 | 189.62 | 116.82 | 60.32 |
| handmade-multimaster.ppt | 9,728 | 2.24 | 13.58 | 17.04 | 7.06 |
| handmade-sparsenotes.ppt | 9,728 | 2.50 | 13.38 | 17.17 | 6.46 |
| pres.ppt | 464,384 | 19.66 | 80.43 | 77.47 | 52.35 |
| sheet.xls | 7,168 | 6.31 | 90.44 | 42.24 | 15.97 |
| handmade-sheet.xlsb | 1,602 | 12.68 | 67.36 | 79.20 | 40.75 |
| 10000-rows.csv | 180,023 | 1064.30 | 16938.89 | 7694.84 | 3517.57 |

Failures: `handmade-scanned.pdf` is image-only (no engine OCRs here). anydoc rejects
`handmade-mixed.pdf` because page 2 needs OCR. The FibBase-only `.doc` files and the `.xlsb`
without `BrtBeginSheetData`, which Markkit failed in the first run, convert since #147.
