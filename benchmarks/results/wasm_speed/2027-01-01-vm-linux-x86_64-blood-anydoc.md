# wasm_speed

Markkit Wasm (Oz, O3), + Blood AnyDoc (--blood DIR), + anydoc Wasm (--anydoc). Corpus: Blood AnyDoc's test fixtures + a 10,000-row CSV. Mira eval `wasm_speed`; time = median per call over 11 timed batches after 2 warm-up batches (`time_ms`, lower is better).

Run 2027-01-01, Markkit c5208e3afbed, vm-linux-x86_64.

| Case | Format | markkit_oz | markkit_o3 | blood | anydoc | input bytes |
|---|---|---:|---:|---:|---:|---:|
| csv/handmade-quoted.csv | csv | 12.2 µs | 6.4 µs | 6.4 µs | 153.1 µs | 66 B |
| csv/handmade-semicolon.csv | csv | 7.6 µs | 3.3 µs | 4.2 µs | 139.8 µs | 30 B |
| csv/handmade-utf16.csv | csv | 7.1 µs | 3.2 µs | 4.5 µs | 139.9 µs | 62 B |
| csv/sheet.csv | csv | 14.7 µs | 6.3 µs | 5.8 µs | 174.0 µs | 210 B |
| docx/handmade-altpath.docx | docx | 77.5 µs | 38.0 µs | 12.4 µs | 91.1 µs | 2.0 KiB |
| docx/handmade-blockstyle.docx | docx | 125.6 µs | 56.7 µs | 29.0 µs | 122.1 µs | 1.5 KiB |
| docx/handmade-manyrefs.docx | docx | 183.0 µs | 72.5 µs | 51.0 µs | 352.1 µs | 1.6 KiB |
| docx/handmade-math.docx | docx | 163.3 µs | 73.7 µs | 27.6 µs | 93.4 µs | 1.5 KiB |
| docx/handmade-numbering.docx | docx | 323.2 µs | 140.1 µs | 51.6 µs | 389.4 µs | 2.8 KiB |
| docx/handmade-ole.docx | docx | 62.5 µs | 33.7 µs | 15.2 µs | 66.5 µs | 2.0 KiB |
| docx/handmade-outline.docx | docx | 74.5 µs | 36.0 µs | 20.3 µs | 78.9 µs | 1.4 KiB |
| docx/handmade-rich.docx | docx | 92.7 µs | 46.9 µs | 23.6 µs | 200.7 µs | 3.2 KiB |
| docx/handmade-strict.docx | docx | 65.6 µs | 34.5 µs | 15.4 µs | 65.1 µs | 1.6 KiB |
| docx/handmade-tables.docx | docx | 70.2 µs | 34.2 µs | 20.9 µs | 73.4 µs | 1.3 KiB |
| docx/text.docx | docx | 1.02 ms | 510.6 µs | 161.7 µs | 1.59 ms | 9.9 KiB |
| pptx/handmade-altpath.pptx | pptx | 65.8 µs | 35.4 µs | 20.3 µs | 60.1 µs | 1.6 KiB |
| pptx/handmade-inherit.pptx | pptx | 108.0 µs | 54.8 µs | 32.8 µs | 176.6 µs | 3.5 KiB |
| pptx/handmade-links.pptx | pptx | 116.5 µs | 60.7 µs | 34.6 µs | 111.2 µs | 2.4 KiB |
| pptx/handmade-math.pptx | pptx | 121.5 µs | 61.6 µs | 43.2 µs | 138.6 µs | 2.6 KiB |
| pptx/handmade-order.pptx | pptx | 99.6 µs | 51.7 µs | 31.9 µs | 98.2 µs | 2.3 KiB |
| pptx/handmade-strict.pptx | pptx | 73.5 µs | 38.8 µs | 21.8 µs | 67.9 µs | 1.7 KiB |
| pptx/pres.pptx | pptx | 412.4 µs | 205.5 µs | 110.9 µs | 1.27 ms | 15.4 KiB |
| xlsx/handmade-merged.xlsx | xlsx | 91.4 µs | 44.3 µs | 24.9 µs | 80.0 µs | 1.6 KiB |
| xlsx/sheet.xlsx | xlsx | 464.0 µs | 228.9 µs | 95.0 µs | 683.2 µs | 6.9 KiB |
| odt/handmade-blockstyle.odt | odt | 69.5 µs | 33.5 µs | 9.5 µs | 56.6 µs | 859 B |
| odt/handmade-defaults.odt | odt | 45.7 µs | 23.1 µs | 7.1 µs | 43.6 µs | 793 B |
| odt/handmade-lists.odt | odt | 56.5 µs | 26.0 µs | 10.8 µs | 46.3 µs | 631 B |
| odt/handmade-manifestcomment.odt | odt | 17.8 µs | 9.9 µs | 5.0 µs | 25.9 µs | 717 B |
| odt/handmade-math.odt | odt | 80.8 µs | 40.5 µs | 12.9 µs | 71.4 µs | 1.5 KiB |
| odt/text.odt | odt | 806.6 µs | 430.4 µs | 64.3 µs | 1.17 ms | 24.9 KiB |
| odp/pres.odp | odp | 1.09 ms | 570.4 µs | 61.6 µs | 1.72 ms | 18.6 KiB |
| ods/handmade-durations.ods | ods | 56.6 µs | 26.4 µs | 13.0 µs | 59.3 µs | 531 B |
| ods/handmade-gaps.ods | ods | 125.2 µs | 61.1 µs | 68.7 µs | 168.3 µs | 561 B |
| ods/sheet.ods | ods | 249.8 µs | 110.2 µs | 59.9 µs | 742.0 µs | 15.8 KiB |
| epub/book.epub | epub | 703.6 µs | 315.2 µs | 63.9 µs | 451.9 µs | 6.0 KiB |
| epub/handmade-css-links.epub | epub | 449.3 µs | 184.5 µs | 46.8 µs | 208.2 µs | 3.2 KiB |
| epub/handmade-features.epub | epub | 386.7 µs | 157.3 µs | 38.2 µs | 164.4 µs | 1.9 KiB |
| epub/handmade-math.epub | epub | 266.1 µs | 107.6 µs | 29.7 µs | 80.5 µs | 1.3 KiB |
| rtf/handmade-bin.rtf | rtf | 77.9 µs | 34.2 µs | 9.5 µs | 85.0 µs | 1.4 KiB |
| rtf/handmade-blockstyle.rtf | rtf | 31.3 µs | 14.1 µs | 4.0 µs | 29.0 µs | 436 B |
| rtf/handmade-cocoa.rtf | rtf | 57.0 µs | 23.4 µs | 8.7 µs | 71.2 µs | 1.4 KiB |
| rtf/handmade-math.rtf | rtf | 35.9 µs | 18.5 µs | 5.7 µs | 74.6 µs | 955 B |
| rtf/handmade-merge.rtf | rtf | 42.2 µs | 16.6 µs | 3.9 µs | 35.3 µs | 475 B |
| rtf/text.rtf | rtf | 773.0 µs | 315.8 µs | 100.0 µs | 1.17 ms | 19.7 KiB |
| pdf/handmade-mixed.pdf | pdf | 122.2 µs | 62.1 µs | 11.2 µs | - | 1.0 KiB |
| pdf/handmade-scanned.pdf | pdf | - | - | - | - | - |
| pdf/text.pdf | pdf | 8.56 ms | 3.70 ms | 290.6 µs | 16.19 ms | 87.9 KiB |
| doc/handmade-blockstyle.doc | doc | 36.4 µs | 8.1 µs | 2.6 µs | 30.9 µs | 9.5 KiB |
| doc/handmade-cyrillic.doc | doc | 12.2 µs | 6.4 µs | 2.3 µs | 17.6 µs | 5.5 KiB |
| doc/handmade-shiftjis.doc | doc | 10.9 µs | 5.7 µs | 2.7 µs | 15.3 µs | 5.5 KiB |
| doc/text.doc | doc | 165.3 µs | 87.9 µs | 14.7 µs | 268.8 µs | 20.0 KiB |
| ppt/handmade-multimaster.ppt | ppt | 20.2 µs | 9.4 µs | 3.6 µs | 18.2 µs | 9.5 KiB |
| ppt/handmade-sparsenotes.ppt | ppt | 19.6 µs | 9.2 µs | 4.0 µs | 18.4 µs | 9.5 KiB |
| ppt/pres.ppt | ppt | 99.0 µs | 64.2 µs | 18.9 µs | 107.2 µs | 453.5 KiB |
| xls/sheet.xls | xls | 53.3 µs | 22.4 µs | 9.3 µs | 130.4 µs | 7.0 KiB |
| xlsb/handmade-sheet.xlsb | xlsb | 92.8 µs | 47.4 µs | 17.7 µs | 98.9 µs | 1.6 KiB |
| csv/10000-rows.csv | csv | 13.11 ms | 5.48 ms | 1.55 ms | 25.83 ms | 175.8 KiB |
| **geomean** |  | 104.3 µs | 49.1 µs | 19.5 µs | 143.4 µs |  |

Failures:

- anydoc on pdf/handmade-mixed.pdf: page 2 of 2 needs OCR
- markkit_oz on pdf/handmade-scanned.pdf: empty output
- markkit_o3 on pdf/handmade-scanned.pdf: empty output
- blood on pdf/handmade-scanned.pdf: Invalid document or size limit
- anydoc on pdf/handmade-scanned.pdf: all 2 pages need OCR
