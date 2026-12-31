# Wasm speed: Markkit vs Blood AnyDoc vs anydoc

Run 2026-12-31 with `just bench-blood-anydoc` (scripts/compare_blood_anydoc.mjs) on Node v22.24.0,
Linux x64, 4-vCPU Intel Xeon cloud VM; Markkit e48c91a4176b, Blood AnyDoc 9735f6c9e489
(prebuilt `docs/anydoc.wasm`), `@firecrawl/anydoc-wasm` 0.2.5. Method copied from Blood
AnyDoc's BENCHMARKS.md: warmed modules, bytes in and Markdown out with a format hint,
2 warm-up + 11 measured batches, median microseconds per conversion. Unlike upstream, every
fixture is timed, not only the ones where Blood equals anydoc byte for byte.

`markkit_oz` is the shipped `wasm-release` profile (opt-level z); `markkit_o3` is `release`
(opt-level 3, thin LTO), closer to Blood's O3 + full LTO build. Both add `bench-all-formats`
(PPTX, ODT/ODP, EPUB, RTF, DOC, PPT), which the published package leaves out.

Module size (bytes): blood 992,985, anydoc 6,698,015, markkit_oz 2,068,292, markkit_o3 2,769,893.

Speed only. This says nothing about output quality: see
[blood-anydoc-2026-12-31.md](blood-anydoc-2026-12-31.md) for AgentDocBench scores. Fixtures are
firecrawl/anydoc's small hand-made test files (MIT), mostly 0.5 to 20 KB, so fixed per-call
cost dominates.

Geometric mean over the 51 files all four convert: Blood 15.5 µs, Markkit O3 54.0 µs,
anydoc 108.4 µs, Markkit Oz 115.2 µs.

| File | Bytes | Blood µs | anydoc µs | Markkit Oz µs | Markkit O3 µs |
|---|---:|---:|---:|---:|---:|
| handmade-quoted.csv | 66 | 4.21 | 97.72 | 8.98 | 3.63 |
| handmade-semicolon.csv | 30 | 2.70 | 92.60 | 5.78 | 2.30 |
| handmade-utf16.csv | 62 | 2.82 | 93.63 | 6.10 | 2.35 |
| sheet.csv | 210 | 3.80 | 116.40 | 15.54 | 5.76 |
| handmade-altpath.docx | 1,998 | 8.82 | 58.53 | 92.96 | 45.36 |
| handmade-blockstyle.docx | 1,549 | 21.00 | 80.90 | 156.93 | 67.77 |
| handmade-manyrefs.docx | 1,594 | 35.83 | 221.97 | 260.90 | 118.86 |
| handmade-math.docx | 1,569 | 19.59 | 61.66 | 137.63 | 64.84 |
| handmade-numbering.docx | 2,892 | 35.79 | 257.66 | 404.19 | 194.96 |
| handmade-ole.docx | 2,053 | 11.06 | 44.99 | 81.83 | 42.48 |
| handmade-outline.docx | 1,413 | 14.17 | 52.69 | 92.87 | 42.99 |
| handmade-rich.docx | 3,268 | 16.61 | 138.55 | 140.53 | 70.57 |
| handmade-strict.docx | 1,635 | 10.78 | 42.27 | 82.33 | 41.39 |
| handmade-tables.docx | 1,348 | 14.86 | 49.07 | 89.89 | 42.13 |
| text.docx | 10,159 | 113.97 | 1098.13 | 1423.80 | 750.11 |
| handmade-altpath.pptx | 1,643 | 14.28 | 39.43 | 84.42 | 43.88 |
| handmade-inherit.pptx | 3,535 | 22.78 | 123.07 | 134.65 | 67.15 |
| handmade-links.pptx | 2,508 | 24.65 | 73.53 | 154.92 | 77.04 |
| handmade-math.pptx | 2,681 | 29.85 | 94.38 | 183.13 | 91.15 |
| handmade-order.pptx | 2,376 | 22.28 | 66.13 | 133.71 | 66.85 |
| handmade-strict.pptx | 1,709 | 15.54 | 44.18 | 94.47 | 47.71 |
| pres.pptx | 15,734 | 79.37 | 851.89 | 845.95 | 470.56 |
| handmade-merged.xlsx | 1,686 | 17.49 | 52.33 | 89.35 | 41.83 |
| sheet.xlsx | 7,106 | 65.51 | 446.42 | 554.71 | 298.20 |
| handmade-blockstyle.odt | 859 | 6.65 | 36.79 | 70.12 | 34.47 |
| handmade-defaults.odt | 793 | 4.68 | 28.11 | 51.53 | 26.38 |
| handmade-lists.odt | 631 | 7.55 | 31.08 | 59.54 | 28.15 |
| handmade-manifestcomment.odt | 717 | 3.26 | 16.47 | 19.67 | 10.07 |
| handmade-math.odt | 1,494 | 8.89 | 45.85 | 84.52 | 41.36 |
| text.odt | 25,489 | 47.03 | 780.47 | 1073.62 | 646.81 |
| pres.odp | 19,065 | 44.69 | 1162.59 | 1612.49 | 960.94 |
| handmade-durations.ods | 531 | 8.34 | 38.62 | 45.47 | 20.39 |
| handmade-gaps.ods | 561 | 48.49 | 107.43 | 89.42 | 43.71 |
| sheet.ods | 16,142 | 40.63 | 497.33 | 220.77 | 109.35 |
| book.epub | 6,167 | 46.19 | 291.47 | 508.48 | 223.16 |
| handmade-css-links.epub | 3,317 | 32.84 | 143.03 | 344.36 | 142.74 |
| handmade-features.epub | 1,957 | 27.42 | 113.05 | 287.43 | 116.56 |
| handmade-math.epub | 1,350 | 20.99 | 52.92 | 196.98 | 79.45 |
| handmade-bin.rtf | 1,392 | 6.73 | 57.97 | 53.53 | 23.16 |
| handmade-blockstyle.rtf | 436 | 2.66 | 19.77 | 21.05 | 9.07 |
| handmade-cocoa.rtf | 1,455 | 6.13 | 48.80 | 38.54 | 15.87 |
| handmade-math.rtf | 955 | 4.13 | 51.64 | 21.99 | 12.64 |
| handmade-merge.rtf | 475 | 2.67 | 24.46 | 28.40 | 11.02 |
| text.rtf | 20,136 | 74.07 | 835.47 | 515.59 | 221.54 |
| handmade-mixed.pdf | 1,067 | 5.63 | page 2 of 2 needs OCR | 79.92 | 28.36 |
| handmade-scanned.pdf | 1,046 | Invalid document or size limit | all 2 pages need OCR | empty | empty |
| text.pdf | 90,060 | 220.87 | 9743.21 | 6067.26 | 2600.41 |
| handmade-blockstyle.doc | 9,728 | 1.85 | 17.77 | DOC extraction error | DOC extraction error |
| handmade-cyrillic.doc | 5,632 | 1.37 | 12.30 | DOC extraction error | DOC extraction error |
| handmade-shiftjis.doc | 5,632 | 1.52 | 10.47 | DOC extraction error | DOC extraction error |
| text.doc | 20,480 | 9.56 | 189.07 | 118.89 | 62.73 |
| handmade-multimaster.ppt | 9,728 | 2.24 | 13.42 | 18.14 | 7.40 |
| handmade-sparsenotes.ppt | 9,728 | 2.43 | 12.98 | 17.88 | 6.74 |
| pres.ppt | 464,384 | 19.92 | 77.20 | 79.99 | 50.17 |
| sheet.xls | 7,168 | 6.14 | 89.49 | 42.15 | 16.40 |
| handmade-sheet.xlsb | 1,602 | 12.48 | 67.05 | empty | empty |
| 10000-rows.csv | 180,023 | 1090.68 | 17033.62 | 11102.44 | 5119.31 |

Failures: `handmade-scanned.pdf` is image-only (no engine OCRs here). anydoc rejects
`handmade-mixed.pdf` because page 2 needs OCR. Markkit rejects three synthetic `.doc` files that
have only a FibBase (no piece table, `0Table` missing) and reads `handmade-sheet.xlsb` as empty
because it has no `BrtBeginSheetData` record.
