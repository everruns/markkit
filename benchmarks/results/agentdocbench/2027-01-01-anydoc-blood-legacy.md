# agentdocbench

Markkit, + anydoc (--anydoc), + Blood AnyDoc (--blood DIR); --legacy adds LibreOffice re-saves. Corpus: AgentDocBench documents (+ legacy DOC/RTF/ODT/PPT/ODP/XLS/ODS). Mira eval `agentdocbench`; headline score `document_score` (mean per format, higher is better); time = median per document of the engine's timed runs (`time_ms`).

Run 2027-01-01, Markkit 8f0145e9d0b3, vm-linux-x86_64.

| Format | anydoc score | blood score | blood_auto score | markkit score | anydoc ms | blood ms | blood_auto ms | markkit ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| csv | 1.000 | 1.000 | n/a | 1.000 | 4.9 | 45.7 | - | 3.6 |
| docx | 0.998 | 0.999 | n/a | 0.999 | 7.1 | 91.0 | - | 4.6 |
| epub | 0.994 | 0.991 | n/a | 0.989 | 9.7 | 91.6 | - | 7.5 |
| html | n/a | n/a | n/a | 1.000 | - | - | - | 16.7 |
| pdf | 0.617 (7 failed) | 0.574 (3 failed) | 0.637 (3 failed) | 0.805 | 80.1 | 134.5 | 136.4 | 44.1 |
| pptx | 0.987 | 0.953 | n/a | 0.995 | 13.6 | 94.0 | - | 5.9 |
| xlsx | 0.967 | 0.967 | n/a | 1.000 | 2.8 | 92.9 | - | 3.4 |
| doc (legacy) | 0.999 | 0.747 | n/a | 0.999 | 4.2 | 34.0 | - | 3.8 |
| odp (legacy) | 0.992 | 0.960 | n/a | 0.992 | 22.4 | 89.7 | - | 9.2 |
| ods (legacy) | 0.967 | 1.000 | n/a | 1.000 | 3.3 | 92.7 | - | 3.3 |
| odt (legacy) | 0.997 | 0.998 | n/a | 0.998 | 4.9 | 90.2 | - | 4.3 |
| ppt (legacy) | 0.747 | 0.747 | n/a | 0.742 | 3.8 | 37.4 | - | 3.8 |
| rtf (legacy) | 0.999 | 0.748 | n/a | 0.998 | 9.3 | 51.3 | - | 4.8 |
| xls (legacy) | 0.967 | 0.506 | n/a | 1.000 | 2.3 | 34.4 | - | 3.0 |

Failures (scored 0):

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
