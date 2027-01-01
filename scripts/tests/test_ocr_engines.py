"""ocr_engines eval: OCR geometry validity checks."""
from pathlib import Path
import sys
import unittest
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'benchmarks/study'))
from ocr_engines import engines, geometry  # noqa: E402


def document(box):
    return {'layout': {'pages': [{'width': 100, 'height': 100, 'spans': [
        {'id': 0, 'ocr': True, 'words': [{'text': 'Hello', 'bbox': box}]}]}]}, 'stats': {'tables': 0}}


class OcrGeometry(unittest.TestCase):
    def test_valid_geometry_counts_words(self):
        self.assertEqual(geometry(document([1, 2, 11, 12]))['words'], 1)

    def test_ocrs_runs_without_path_and_with_pinned_models(self):
        built = engines({"MARKKIT_OCR_BIN": "/bin/mk", "MARKKIT_OCR_MODELS": "/m"})
        argv, env = built["ocrs"]
        self.assertEqual(env["PATH"], "")
        self.assertIn("/m/text-detection.onnx", argv("x.pdf"))
        self.assertNotEqual(built["tesseract"][1].get("PATH"), "")

    def test_invalid_geometry_cannot_pass_via_text_quality(self):
        for box in [[0, 0, float('nan'), 1], [-1, 0, 10, 10], [1, 1, 1, 2], [0, 0, 101, 10]]:
            with self.subTest(box=box), self.assertRaises(AssertionError):
                geometry(document(box))
