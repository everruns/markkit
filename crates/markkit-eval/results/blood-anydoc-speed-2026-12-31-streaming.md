# Wasm speed after streaming the Office XML parsers

Re-run of [blood-anydoc-speed-2026-12-31.md](blood-anydoc-speed-2026-12-31.md) (same script, fixtures,
machine type and Blood/anydoc builds) after DOCX (#154), PPTX (#155), ODT/ODP (#157) and the
XLSX workbook/styles/relationship parts (#158) moved from the `xml.rs` tree to the `xml::Pull`
event stream. Markkit main 39d4d623. Node v22.24.0, Linux x64, 4-vCPU cloud VM. Median
microseconds per conversion, warmed modules.

Module size (bytes): blood 992,985, anydoc 6,698,015, markkit_oz 2,247,242, markkit_o3 3,037,799
(Markkit grew with the opt-in streaming HTML tree builder, #156).

Geometric mean over the 55 files all four convert, before → after:

| Engine | Before µs | After µs |
|---|---:|---:|
| Blood AnyDoc | 13.5 | 13.5 |
| anydoc | 95.7 | 95.8 |
| Markkit Oz | 88.7 | 75.4 |
| Markkit O3 | 40.3 | 34.5 |

By format (geometric mean per format; Blood and anydoc unchanged within noise):

| Format | Files | Markkit O3 before | after | Markkit Oz before | after | Blood | anydoc |
|---|---:|---:|---:|---:|---:|---:|---:|
| CSV | 5 | 11.4 | 11.4 | 28.6 | 29.6 | 10.4 | 277.6 |
| DOC | 4 | 8.8 | 9.0 | 19.3 | 19.8 | 2.4 | 26.1 |
| DOCX | 11 | 63.1 | 45.3 | 138.8 | 95.7 | 19.9 | 101.3 |
| EPUB | 4 | 118.1 | 119.0 | 297.2 | 297.9 | 30.2 | 125.0 |
| ODP | 1 | 715.9 | 424.1 | 1222.9 | 743.0 | 44.1 | 1164.7 |
| ODS | 3 | 39.4 | 39.2 | 88.4 | 86.9 | 25.1 | 128.7 |
| ODT | 6 | 35.9 | 28.0 | 73.1 | 57.3 | 8.1 | 52.1 |
| PDF | 1 | 2537.9 | 2602.1 | 5832.8 | 5921.1 | 219.9 | 9662.9 |
| PPT | 3 | 13.4 | 13.3 | 28.3 | 29.0 | 4.9 | 23.7 |
| PPTX | 7 | 63.6 | 45.3 | 131.3 | 88.1 | 25.1 | 97.7 |
| RTF | 6 | 21.8 | 21.6 | 48.6 | 49.4 | 6.7 | 62.2 |
| XLS | 1 | 16.0 | 16.0 | 42.2 | 42.0 | 6.2 | 89.1 |
| XLSB | 1 | 40.7 | 37.3 | 79.2 | 71.1 | 12.5 | 67.3 |
| XLSX | 2 | 91.6 | 72.3 | 191.7 | 153.6 | 33.5 | 153.2 |

Output was identical to the tree-based parsers on the real and mutated corpora listed in each
PR. The formats the streaming work touched (DOCX, PPTX, ODT, ODP, XLSX) dropped 20-45%; the
others moved within noise. Blood AnyDoc stays about 2.5x faster per call on these tiny files.

## Per file

| File | Bytes | Blood µs | anydoc µs | Markkit Oz µs | Markkit O3 µs |
|---|---:|---:|---:|---:|---:|
| handmade-quoted.csv | 66 | 4.07 | 97.03 | 8.22 | 3.12 |
| handmade-semicolon.csv | 30 | 2.68 | 92.78 | 5.79 | 2.06 |
| handmade-utf16.csv | 62 | 2.86 | 93.42 | 5.78 | 2.04 |
| sheet.csv | 210 | 3.77 | 116.22 | 10.52 | 4.16 |
| handmade-altpath.docx | 1,998 | 8.58 | 57.27 | 56.05 | 28.34 |
| handmade-blockstyle.docx | 1,549 | 20.51 | 80.26 | 93.19 | 39.69 |
| handmade-manyrefs.docx | 1,594 | 35.46 | 218.38 | 124.88 | 52.06 |
| handmade-math.docx | 1,569 | 19.45 | 60.67 | 116.40 | 51.96 |
| handmade-numbering.docx | 2,892 | 34.93 | 257.71 | 228.66 | 99.74 |
| handmade-ole.docx | 2,053 | 10.87 | 44.12 | 48.10 | 25.53 |
| handmade-outline.docx | 1,413 | 14.11 | 52.59 | 55.89 | 26.01 |
| handmade-rich.docx | 3,268 | 16.59 | 138.84 | 70.16 | 35.41 |
| handmade-strict.docx | 1,635 | 10.86 | 42.72 | 50.45 | 26.07 |
| handmade-tables.docx | 1,348 | 14.82 | 48.33 | 52.47 | 25.20 |
| text.docx | 10,159 | 113.02 | 1098.98 | 713.27 | 354.18 |
| handmade-altpath.pptx | 1,643 | 14.22 | 39.65 | 50.11 | 26.98 |
| handmade-inherit.pptx | 3,535 | 22.66 | 123.84 | 81.73 | 40.77 |
| handmade-links.pptx | 2,508 | 24.58 | 73.74 | 89.06 | 45.48 |
| handmade-math.pptx | 2,681 | 29.81 | 94.23 | 89.22 | 44.90 |
| handmade-order.pptx | 2,376 | 22.27 | 66.04 | 75.50 | 38.37 |
| handmade-strict.pptx | 1,709 | 15.45 | 44.17 | 56.15 | 28.85 |
| pres.pptx | 15,734 | 78.27 | 851.92 | 299.10 | 156.66 |
| handmade-merged.xlsx | 1,686 | 17.32 | 52.81 | 70.74 | 31.92 |
| sheet.xlsx | 7,106 | 64.91 | 444.68 | 333.62 | 163.91 |
| handmade-blockstyle.odt | 859 | 6.47 | 37.22 | 50.20 | 23.61 |
| handmade-defaults.odt | 793 | 4.58 | 28.50 | 34.14 | 16.95 |
| handmade-lists.odt | 631 | 7.43 | 30.84 | 41.64 | 18.23 |
| handmade-manifestcomment.odt | 717 | 3.24 | 16.90 | 14.00 | 7.26 |
| handmade-math.odt | 1,494 | 8.66 | 46.22 | 63.13 | 28.48 |
| text.odt | 25,489 | 45.04 | 783.77 | 563.15 | 317.27 |
| pres.odp | 19,065 | 44.05 | 1164.67 | 743.03 | 424.14 |
| handmade-durations.ods | 531 | 8.27 | 38.51 | 41.96 | 18.02 |
| handmade-gaps.ods | 561 | 47.47 | 110.58 | 85.65 | 40.24 |
| sheet.ods | 16,142 | 40.37 | 500.22 | 182.53 | 82.86 |
| book.epub | 6,167 | 46.52 | 290.52 | 480.69 | 204.12 |
| handmade-css-links.epub | 3,317 | 32.83 | 143.56 | 324.62 | 128.22 |
| handmade-features.epub | 1,957 | 26.45 | 112.40 | 273.99 | 106.38 |
| handmade-math.epub | 1,350 | 20.56 | 52.03 | 184.15 | 71.99 |
| handmade-bin.rtf | 1,392 | 6.75 | 57.81 | 53.47 | 23.09 |
| handmade-blockstyle.rtf | 436 | 2.67 | 19.90 | 20.91 | 9.07 |
| handmade-cocoa.rtf | 1,455 | 6.08 | 48.45 | 39.19 | 15.89 |
| handmade-math.rtf | 955 | 4.07 | 51.63 | 22.48 | 12.59 |
| handmade-merge.rtf | 475 | 2.68 | 24.03 | 28.30 | 10.90 |
| text.rtf | 20,136 | 74.43 | 837.04 | 522.64 | 222.06 |
| handmade-mixed.pdf | 1,067 | 5.57 | — | 81.34 | 28.44 |
| handmade-scanned.pdf | 1,046 | — | — | — | — |
| text.pdf | 90,060 | 219.87 | 9662.95 | 5921.14 | 2602.10 |
| handmade-blockstyle.doc | 9,728 | 1.61 | 17.72 | 13.67 | 6.51 |
| handmade-cyrillic.doc | 5,632 | 1.48 | 12.84 | 10.42 | 4.43 |
| handmade-shiftjis.doc | 5,632 | 1.57 | 10.81 | 9.12 | 3.78 |
| text.doc | 20,480 | 9.34 | 189.69 | 117.51 | 60.59 |
| handmade-multimaster.ppt | 9,728 | 2.27 | 13.45 | 17.49 | 6.86 |
| handmade-sparsenotes.ppt | 9,728 | 2.52 | 13.11 | 17.46 | 6.42 |
| pres.ppt | 464,384 | 20.01 | 75.23 | 79.58 | 53.97 |
| sheet.xls | 7,168 | 6.23 | 89.12 | 42.04 | 15.95 |
| handmade-sheet.xlsb | 1,602 | 12.49 | 67.29 | 71.14 | 37.35 |
| 10000-rows.csv | 180,023 | 1054.34 | 16858.30 | 7891.02 | 3535.30 |
