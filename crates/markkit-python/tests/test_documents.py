"""Structured byte extraction, including PDF tables and source geometry."""
import unittest
from pathlib import Path

import markkit


def pdf(content):
    return ("%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n"
            "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n"
            "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n"
            "4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n"
            f"5 0 obj << /Length {len(content)} >> stream\n{content}\nendstream endobj\n"
            "trailer << /Root 1 0 R >>\n%%EOF").encode()


ENCRYPTED = Path(__file__).resolve().parents[2] / "markkit/tests/fixtures/pdf-encrypted"


class Documents(unittest.TestCase):
    def test_encrypted_pdf_password(self):
        data = (ENCRYPTED / "aes-256-user.pdf").read_bytes()
        with self.assertRaisesRegex(RuntimeError, "PDF password"):
            markkit.extract_document_sync(data, file_name="a.pdf")
        e = markkit.extract_document_sync(data, file_name="a.pdf", pdf_password="secret")
        self.assertEqual(e["markdown"].strip(), "Encrypted hello")
        open_file = (ENCRYPTED / "rc4-128.pdf").read_bytes()
        self.assertEqual(markkit.extract_document_sync(open_file, file_name="a.pdf")["markdown"].strip(), "Encrypted hello")

    def test_html_renderer(self):
        page = "<!doctype html><title>T</title><h1>Hi</h1><p>a &amp; b</p>"
        tree = markkit.extract_html_sync_with_options(page)
        for mode in ("tree", "auto", "streaming"):
            self.assertEqual(markkit.extract_html_sync_with_options(page, html_renderer=mode), tree)
        odd = "<b>1<marquee>2</marquee>3"
        self.assertEqual(markkit.extract_html_sync_with_options(odd, html_renderer="auto"),
                         markkit.extract_html_sync_with_options(odd))
        with self.assertRaisesRegex(RuntimeError, "streaming HTML renderer"):
            markkit.extract_html_sync_with_options(odd, html_renderer="streaming")
        with self.assertRaisesRegex(ValueError, "tree, streaming or auto"):
            markkit.extract_html_sync_with_options(odd, html_renderer="fast")

    def test_pdf_rtl(self):
        data = (ENCRYPTED.parent / "pdf-rtl/visual-he.pdf").read_bytes()
        self.assertEqual(markkit.extract_document_sync(data, file_name="a.pdf")["markdown"].strip(), "שלום עולם")
        kept = markkit.extract_document_sync(data, file_name="a.pdf", pdf_rtl="preserve")
        self.assertEqual(kept["markdown"].strip(), "םלוע םולש")
        with self.assertRaisesRegex(ValueError, "visual-rtl"):
            markkit.extract_document_sync(data, file_name="a.pdf", pdf_rtl="sideways")

    def test_retrieval_chunks(self):
        html = b"<h2>Install</h2><p>Run the installer now.</p><h2>Usage</h2><p>Call it.</p>"
        plain = markkit.extract_document_sync(html, content_type="text/html")
        self.assertNotIn("chunks", plain)
        e = markkit.extract_document_sync(html, content_type="text/html", chunk_words=64)
        self.assertEqual([c["headings"] for c in e["chunks"]], [["Install"], ["Usage"]])
        self.assertEqual(e["chunks"][0]["text"], "## Install\n\nRun the installer now.")
        self.assertEqual(len(e["chunks"][0]["id"]), 16)
        with self.assertRaisesRegex(RuntimeError, "max_output_size"):
            markkit.extract_document_sync(html, content_type="text/html", chunk_words=64,
                                          limits=markkit.Limits(max_output_size=len(plain["markdown"]) + 5))

    def test_pdf_layout_and_limits(self):
        data = pdf("BT /F1 10 Tf 10 100 Td (Hi) Tj ET")
        plain = markkit.extract_document_sync(data, file_name="a.pdf")
        self.assertNotIn("layout", plain)
        e = markkit.extract_document_sync(data, file_name="a.pdf", pdf_layout=True)
        self.assertEqual(e["markdown"], plain["markdown"])
        self.assertEqual(e["layout"]["pages"][0]["blocks"][0]["kind"], "paragraph")
        self.assertEqual(e["layout"]["pages"][0]["spans"][0]["baseline"], [[10, 300], [20, 300]])
        with self.assertRaisesRegex(RuntimeError, "max_nodes"):
            markkit.extract_document_sync(data, file_name="a.pdf", pdf_layout=True, limits=markkit.Limits(max_nodes=1))

    def test_ocr_backend_validation_and_lazy_models(self):
        data = pdf("BT /F1 10 Tf 10 100 Td (Hi) Tj ET")
        with self.assertRaisesRegex(ValueError, "tesseract or ocrs"):
            markkit.extract_document_sync(data, pdf_ocr_backend="unknown")
        result = markkit.extract_document_sync(data, pdf_ocr=True, pdf_ocr_backend="ocrs", pdf_ocr_detection_model="unused.onnx", pdf_ocr_recognition_model="unused.onnx")
        self.assertEqual(result["markdown"], "Hi\n")

    def test_borderless_table(self):
        content = "\n".join(f"BT /F1 10 Tf 10 {y} Td ({a}) Tj ET BT /F1 10 Tf 150 {y} Td ({b}) Tj ET" for y, a, b in [(300, "Item", "Qty"), (280, "Apples", "3"), (260, "Pears", "2")])
        e = markkit.extract_document_sync(pdf(content), file_name="a.pdf", pdf_layout=True)
        self.assertEqual(e["stats"]["tables"], 1)
        self.assertIn("| Apples | 3 |", e["markdown"])
        self.assertEqual(e["layout"]["pages"][0]["blocks"][0]["kind"], "table")

    def test_pdf_pages_split_and_layout_mode(self):
        content = "\n".join(f"BT /F1 10 Tf 10 {y} Td ({a}) Tj ET BT /F1 10 Tf 150 {y} Td ({b}) Tj ET" for y, a, b in [(300, "Item", "Qty"), (280, "Apples", "3"), (260, "Pears", "2")])
        e = markkit.extract_document_sync(pdf(content), file_name="a.pdf", pdf_pages="1", split_pages=True)
        self.assertEqual(len(e["pages"]), 1)
        page = e["pages"][0]
        self.assertEqual((page["page"], page["width"], page["height"], page["has_text"]), (1, 300.0, 400.0, True))
        self.assertIn("| Apples | 3 |", page["markdown"])
        raw = markkit.extract_document_sync(pdf(content), file_name="a.pdf", pdf_layout_mode="raw")
        self.assertNotIn("|", raw["markdown"])
        self.assertNotIn("pages", raw)
        for bad in [dict(pdf_pages="2"), dict(pdf_pages="0"), dict(pdf_layout_mode="grid")]:
            with self.assertRaises((ValueError, RuntimeError)):
                markkit.extract_document_sync(pdf(content), file_name="a.pdf", **bad)


if __name__ == "__main__":
    unittest.main()
