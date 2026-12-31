"""Unit tests for the Markkit vs anydoc comparison report (no converters run)."""
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "scripts/public_benchmarks"))
import compare_anydoc  # noqa: E402


def doc(fmt, markkit, anydoc, corpus="native"):
    doc_id = f"{fmt}-{markkit['document_score']}-{anydoc.get('document_score', 'na')}"
    return {"corpus": corpus, "id": doc_id, "format": fmt, "markkit": markkit, "anydoc": anydoc}


class SummaryTest(unittest.TestCase):
    def test_failures_count_as_zero_and_are_excluded_from_both_converted(self):
        results = [
            doc("pdf", {"document_score": 0.8, "median_ms": 10}, {"document_score": 0.9, "median_ms": 20}),
            doc("pdf", {"document_score": 0.6, "median_ms": 30}, {"document_score": 0.0, "error": "needs OCR"}),
            doc("html", {"document_score": 1.0, "median_ms": 5}, {"unsupported": True}),
        ]
        [row] = compare_anydoc.summary(results)
        self.assertEqual(row["format"], "pdf")
        self.assertEqual(row["docs"], 2)
        self.assertAlmostEqual(row["markkit_score"], 0.7)
        self.assertAlmostEqual(row["anydoc_score"], 0.45)
        self.assertEqual(row["both_converted"], 1)
        self.assertAlmostEqual(row["markkit_score_both"], 0.8)
        self.assertAlmostEqual(row["anydoc_score_both"], 0.9)
        self.assertEqual((row["markkit_errors"], row["anydoc_errors"]), (0, 1))
        self.assertEqual(row["markkit_median_ms"], 20)
        self.assertEqual(row["anydoc_median_ms"], 20)

    def test_report_lists_unsupported_formats_and_failures(self):
        results = [
            doc("pdf", {"document_score": 0.6, "median_ms": 30}, {"document_score": 0.0, "error": "needs OCR"}),
            doc("html", {"document_score": 1.0, "median_ms": 5}, {"unsupported": True}),
        ]
        report = compare_anydoc.markdown_report(
            compare_anydoc.summary(results), results,
            {"date": "2026-12-30", "platform": "Linux x86_64", "markkit_revision": "0" * 40})
        self.assertIn("anydoc has no reader for: html", report)
        self.assertIn("anydoc on pdf-0.6-0.0 (pdf): needs OCR", report)
        self.assertIn("| native | pdf | 1 | 0.600 | 0.000 | 0: - / - |", report)

    def test_blood_columns_cover_its_formats_and_pdf_only_auto_layout(self):
        tools = ["markkit", "anydoc", "blood", "blood_auto"]
        results = [
            {**doc("pdf", {"document_score": 0.8, "median_ms": 10}, {"document_score": 0.0, "error": "needs OCR"}),
             "blood": {"document_score": 0.5, "median_ms": 40}, "blood_auto": {"document_score": 0.7, "median_ms": 50}},
            {**doc("xls", {"document_score": 1.0, "median_ms": 2}, {"document_score": 0.9, "median_ms": 3}),
             "blood": {"document_score": 0.0, "error": "bad"}, "blood_auto": {"unsupported": True}},
        ]
        pdf, xls = sorted(compare_anydoc.summary(results, tools), key=lambda r: r["format"])
        self.assertAlmostEqual(pdf["blood_auto_score"], 0.7)
        self.assertIsNone(xls["blood_auto_score"])
        self.assertEqual(xls["blood_errors"], 1)
        report = compare_anydoc.markdown_report(
            [pdf, xls], results, {"date": "2026-12-31", "platform": "Linux x86_64", "markkit_revision": "0" * 40,
                                  "blood_revision": "1" * 40}, tools)
        self.assertIn("| native | xls | 1 | 1.000 | 0.900 | 0.000 | - | 1: 1.000 / 0.900 |", report)
        self.assertIn("blood on xls-1.0-0.9 (xls): bad", report)
        self.assertIn("|---|---|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|---|", report)


if __name__ == "__main__":
    unittest.main()
