# Markkit vs anydoc 0.2.5 vs Blood AnyDoc

Run 2026-12-31 on Linux x86_64; Markkit e48c91a4176b, Blood AnyDoc 9735f6c9e489.
AgentDocBench document score (0 to 1, higher is better), mean per format over documents
anydoc supports; median wall time per conversion including process start.
`legacy` rows are the DOCX/PPTX/XLSX documents re-saved by LibreOffice.

"Both converted" repeats the Markkit and anydoc means over documents neither failed on.

`blood_auto` is Blood AnyDoc with `--layout auto` (PDF only). Blood runs as
`node cli.mjs`, so its times include Node start and Wasm compile.

| Corpus | Format | Docs | markkit | anydoc | blood | blood_auto | Both converted (M / A) | markkit ms | anydoc ms | blood ms | blood_auto ms | Errors (markkit/anydoc/blood/blood_auto) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| legacy | doc | 3 | 0.999 | 0.999 | 0.747 | - | 3: 0.999 / 0.999 | 2.9 | 3.6 | 31.4 | - | 0/0/0/- |
| legacy | odp | 2 | 0.992 | 0.992 | 0.960 | - | 2: 0.992 / 0.992 | 9.9 | 14.7 | 77.1 | - | 0/0/0/- |
| legacy | ods | 2 | 1.000 | 0.967 | 1.000 | - | 2: 1.000 / 0.967 | 2.8 | 2.5 | 76.2 | - | 0/0/0/- |
| legacy | odt | 3 | 0.998 | 0.997 | 0.998 | - | 3: 0.998 / 0.997 | 4.1 | 3.7 | 74.5 | - | 0/0/0/- |
| legacy | ppt | 2 | 0.742 | 0.747 | 0.747 | - | 2: 0.742 / 0.747 | 3.1 | 2.5 | 31.5 | - | 0/0/0/- |
| legacy | rtf | 3 | 0.998 | 0.999 | 0.748 | - | 3: 0.998 / 0.999 | 3.8 | 7.2 | 42.9 | - | 0/0/0/- |
| legacy | xls | 2 | 1.000 | 0.967 | 0.506 | - | 2: 1.000 / 0.967 | 2.4 | 1.7 | 27.6 | - | 0/0/0/- |
| native | csv | 2 | 1.000 | 1.000 | 1.000 | - | 2: 1.000 / 1.000 | 3.3 | 3.3 | 37.2 | - | 0/0/0/- |
| native | docx | 3 | 0.999 | 0.998 | 0.999 | - | 3: 0.999 / 0.998 | 4.7 | 5.2 | 75.2 | - | 0/0/0/- |
| native | epub | 3 | 0.989 | 0.994 | 0.991 | - | 3: 0.989 / 0.994 | 6.2 | 7.7 | 78.8 | - | 0/0/0/- |
| native | pdf | 23 | 0.805 | 0.617 | 0.574 | 0.637 | 16: 0.932 / 0.887 | 35.2 | 58.9 | 116.9 | 112.9 | 0/7/3/3 |
| native | pptx | 2 | 0.995 | 0.987 | 0.953 | - | 2: 0.995 / 0.987 | 7.9 | 7.3 | 82.5 | - | 0/0/0/- |
| native | xlsx | 2 | 1.000 | 0.967 | 0.967 | - | 2: 1.000 / 0.967 | 2.8 | 2.1 | 75.0 | - | 0/0/0/- |

anydoc has no reader for: html.

Conversion failures (scored 0):

- anydoc on paper-rankone (pdf): error: page 12 of 27 needs OCR
- anydoc on fin-bls-realer (pdf): error: pages 3-4 of 5 need OCR
- anydoc on fin-census-income (pdf): error: page 9 of 10 needs OCR
- anydoc on scan-nasa-budget (pdf): error: all 3 pages need OCR
- blood on scan-nasa-budget (pdf): blood-anydoc: Invalid document or size limit
- blood_auto on scan-nasa-budget (pdf): blood-anydoc: Invalid document or size limit
- anydoc on scan-nasa-notes (pdf): error: all 3 pages need OCR
- blood on scan-nasa-notes (pdf): blood-anydoc: Invalid document or size limit
- blood_auto on scan-nasa-notes (pdf): blood-anydoc: Invalid document or size limit
- anydoc on scan-oklahoma-address (pdf): error: all 7 pages need OCR
- blood on scan-oklahoma-address (pdf): blood-anydoc: Invalid document or size limit
- blood_auto on scan-oklahoma-address (pdf): blood-anydoc: Invalid document or size limit
- anydoc on slides-nasa-clarreo (pdf): error: pages 9, 15 of 15 need OCR
