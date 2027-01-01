"""`ocr` eval and gate: corpus pins, PDF wrapping, metrics, report mapping and gates."""
import hashlib
import json
from pathlib import Path
import shlex
import struct
import sys
import tempfile
import unittest
import unittest.mock
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "benchmarks/study"))
import ocr as v  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]


def png(width, height, rows, filter_type=0):
    """Stdlib 8-bit grayscale PNG; filter_type 1 (Sub) exercises unfiltering."""
    raw = bytearray()
    for row in rows:
        if filter_type == 1:
            raw += bytes([1]) + bytes((row[i] - (row[i - 1] if i else 0)) & 0xFF for i in range(width))
        else:
            raw += bytes([0]) + bytes(row)
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 0, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(bytes(raw))) + chunk(b'IEND', b''))


def corpus(directory, cases):
    (directory / 'pages').mkdir()
    (directory / 'truth').mkdir()
    entries = []
    for case_id, truth, language, slice_name in cases:
        image = png(4, 2, [[0, 50, 100, 150], [200, 210, 220, 230]])
        (directory / 'pages' / f'{case_id}.png').write_bytes(image)
        (directory / 'truth' / f'{case_id}.txt').write_text(truth, encoding='utf-8')
        entries.append(dict(id=case_id, slice=slice_name, language=language, image=f'pages/{case_id}.png',
                            image_sha256=hashlib.sha256(image).hexdigest(), dpi=72, rotate=0,
                            truth=f'truth/{case_id}.txt',
                            truth_sha256=hashlib.sha256(truth.encode()).hexdigest()))
    (directory / 'manifest.json').write_text(json.dumps(dict(version=1, cases=entries)))


class Corpus(unittest.TestCase):
    def test_committed_corpus_matches_manifest_and_baseline(self):
        cases = v.load_manifest(v.CORPUS)
        slices = {case['slice'] for case in cases}
        for required in ['clean', 'noisy', 'skewed', 'rotated', 'multi-column', 'table', 'small-font',
                         'low-dpi', 'cyrillic', 'cjk']:
            self.assertIn(required, slices)
        baseline = json.loads((v.CORPUS / 'baseline.json').read_text())
        self.assertEqual(set(baseline['cases']), {case['id'] for case in cases})
        self.assertEqual(baseline['reference'], 'tesseract')
        for case in cases:
            v.png_to_pdf(case['png'], case['dpi'], case['rotate'])

    def test_tampered_image_or_truth_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            corpus(directory, [('a', 'Hello world', 'eng', 'clean')])
            v.load_manifest(directory)
            (directory / 'truth' / 'a.txt').write_text('Hello there')
            with self.assertRaisesRegex(ValueError, 'ground truth hash'):
                v.load_manifest(directory)

    def test_paths_cannot_escape_the_corpus(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            corpus(directory, [('a', 'x', 'eng', 'clean')])
            manifest = json.loads((directory / 'manifest.json').read_text())
            manifest['cases'][0]['image'] = '../../etc/passwd'
            (directory / 'manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, 'escapes'):
                v.load_manifest(directory)

    def test_duplicate_ids_and_bad_rotation_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            corpus(directory, [('a', 'x', 'eng', 'clean'), ('a', 'x', 'eng', 'clean')])
            with self.assertRaisesRegex(ValueError, 'duplicate'):
                v.load_manifest(directory)
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            corpus(directory, [('a', 'x', 'eng', 'clean')])
            manifest = json.loads((directory / 'manifest.json').read_text())
            manifest['cases'][0]['rotate'] = 45
            (directory / 'manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, 'rotation'):
                v.load_manifest(directory)


class PdfWrapper(unittest.TestCase):
    def test_png_stream_is_embedded_with_predictor_and_page_is_sized_by_dpi(self):
        rows = [[0, 50, 100, 150], [200, 210, 220, 230]]
        for filter_type in (0, 1):
            image = png(4, 2, rows, filter_type)
            pdf = v.png_to_pdf(image, dpi=144, rotate=90)
            start = pdf.index(b'stream\n', pdf.index(b'/Subtype /Image')) + 7
            stream = pdf[start:pdf.index(b'\nendstream', start)]
            self.assertEqual(stream, image[41:41 + len(stream)])
            self.assertIn(b'/MediaBox [0 0 2.0000 1.0000] /Rotate 90', pdf)
            self.assertIn(b'/Predictor 15 /Colors 1 /BitsPerComponent 8 /Columns 4', pdf)
            self.assertTrue(pdf.startswith(b'%PDF-1.7') and pdf.endswith(b'%%EOF\n'))

    def test_unsupported_or_hostile_png_is_rejected(self):
        good = png(4, 2, [[0] * 4, [0] * 4])
        for bad in [b'not a png', good[:30], good.replace(b'IHDR' + struct.pack('>II', 4, 2) + b'\x08\x00',
                                                           b'IHDR' + struct.pack('>II', 4, 2) + b'\x08\x02')]:
            with self.subTest(bad=bad[:20]), self.assertRaises(ValueError):
                v.png_to_pdf(bad, 72)
        with self.assertRaises(ValueError):
            v.png_to_pdf(b'\x89PNG\r\n\x1a\n' + b'\0' * v.MAX_PNG_BYTES, 72)
        # Decompression is capped at the declared image size (zip bomb).
        idat = zlib.compress(b'\0' * 50_000_000)
        header = png(4, 2, [[0] * 4, [0] * 4])
        bomb = header[:33] + struct.pack('>I', len(idat)) + b'IDAT' + idat + b'\0\0\0\0' + header[-12:]
        with self.assertRaisesRegex(ValueError, 'wrong size'):
            v.png_to_pdf(bomb, 72)


class Metrics(unittest.TestCase):
    def test_markdown_syntax_is_not_counted_as_recognition_error(self):
        truth = 'Title\n\nRegion\tUnits\nNorth\t1,240\n'
        markdown = '# Title\n\n| Region | Units |\n| --- | --- |\n| North | 1,240 |\n'
        self.assertEqual(v.score(truth, markdown, 'eng')['cer'], 0)
        self.assertEqual(v.score('a-b (c).', 'a\\-b \\(c\\)\\.', 'eng')['cer'], 0)

    def test_cer_and_wer(self):
        scores = v.score('hello world', 'hallo world', 'eng')
        self.assertAlmostEqual(scores['cer'], 1 / 11, places=4)
        self.assertEqual(scores['wer'], 0.5)
        self.assertEqual(v.score('hello', '', 'eng')['cer'], 1)
        self.assertEqual(v.score('hi', 'a much longer hallucination', 'eng')['cer'], 1)

    def test_cjk_ignores_spacing_and_has_no_wer(self):
        scores = v.score('图书馆开放', '图 书馆 开放', 'chi_sim')
        self.assertEqual(scores['cer'], 0)
        self.assertIsNone(scores['wer'])

    def test_reading_order_drops_when_columns_swap(self):
        truth = 'first column line one\nfirst column line two\nsecond column line one\nsecond column line two'
        ordered = v.normalize(truth, 'eng')
        swapped = v.normalize('second column line one second column line two first column line one first column line two', 'eng')
        self.assertEqual(v.reading_order(truth.split('\n'), ordered, 'eng'), 1)
        self.assertLess(v.reading_order(truth.split('\n'), swapped, 'eng'), 1)
        self.assertIsNone(v.reading_order(['ab'], 'ab', 'eng'))


class Gates(unittest.TestCase):
    reference = {'clean': dict(cases=1, cer=0.0, wer=0.0, reading_order=1.0),
                 'cjk': dict(cases=1, cer=0.05, wer=None, reading_order=1.0)}

    def test_candidate_must_match_reference_on_every_slice(self):
        self.assertEqual(v.compare(self.reference, self.reference, v.TOLERANCE), [])
        worse = dict(self.reference, cjk=dict(cases=1, cer=0.2, wer=None, reading_order=1.0))
        self.assertTrue(any('cjk: CER' in f for f in v.compare(worse, self.reference, v.TOLERANCE)))
        missing = {'clean': self.reference['clean']}
        self.assertIn('cjk: missing', v.compare(missing, self.reference, v.TOLERANCE))

    def test_baseline_gate_fails_on_regression_error_or_coverage_change(self):
        baseline = dict(cases={'a': dict(cer=0.0, wer=0.0, reading_order=1.0)})
        ok = [dict(id='a', engines={'r': dict(status='ok', scores=dict(cer=0.01, wer=0.0, reading_order=1.0))})]
        self.assertEqual(v.baseline_failures(ok, 'r', baseline, v.BASELINE_TOLERANCE), [])
        bad = [dict(id='a', engines={'r': dict(status='ok', scores=dict(cer=0.5, wer=0.6, reading_order=0.2))})]
        self.assertEqual(len(v.baseline_failures(bad, 'r', baseline, v.BASELINE_TOLERANCE)), 3)
        error = [dict(id='a', engines={'r': dict(status='error', error='boom', scores=dict(v.FAILED_SCORE))})]
        self.assertIn('a: error: boom', v.baseline_failures(error, 'r', baseline, v.BASELINE_TOLERANCE))
        extra = ok + [dict(id='b', engines=ok[0]['engines'])]
        self.assertIn('baseline covers', v.baseline_failures(extra, 'r', baseline, v.BASELINE_TOLERANCE)[0])

    def test_argument_validation(self):
        for argv in [['--engines', 'nope'], ['--engines', 'tesseract', '--reference', 'ocrs'],
                     ['--command-engine', 'noequals'], ['--runs', '0'],
                     ['--command-engine', 'tesseract=x']]:
            with self.subTest(argv=argv), self.assertRaises(SystemExit):
                v.parse_args(argv)


def in_process(_args, _cases, env):
    """Run the `ocr` eval in this process (no mira host): the report shape the gate reads."""
    sys.path.insert(0, str(ROOT / 'benchmarks/study/vendor'))
    import mira
    ev = v.ocr_eval(mira, env)
    cases = []
    for sample in ev.samples:
        for target in ev.targets:
            t = ev.subject(sample, mira.RunCx(target=target.label))
            cases.append(dict(eval='ocr', sample=sample.id, target=target.label,
                              transcript=dict(error=t.error, metrics=t.metrics, metadata=t.metadata)))
    return dict(cases=cases)


class EndToEnd(unittest.TestCase):
    def test_report_maps_unsupported_and_errors_to_failed_scores(self):
        cases = [dict(id='a', slice='clean', language='eng', image_sha256='x')]
        report = dict(cases=[
            dict(eval='ocr', sample='a', target='t', transcript=dict(metrics=dict(ocr_cer=0.1, ocr_wer=0.2, ocr_reading_order=1.0, time_ms=1500.0))),
            dict(eval='ocr', sample='a', target='o', transcript=dict(error='no', metadata=dict(unsupported=True))),
            dict(eval='wcxb', sample='a', target='x', transcript={})])
        rows = v.report_results(report, cases)
        self.assertEqual(rows[0]['engines']['t']['scores'], dict(cer=0.1, wer=0.2, reading_order=1.0))
        self.assertEqual(rows[0]['engines']['t']['median_seconds'], 1.5)
        self.assertEqual(rows[0]['engines']['o']['status'], 'unsupported')
        self.assertEqual(rows[0]['engines']['o']['scores'], v.FAILED_SCORE)
        self.assertNotIn('x', rows[0]['engines'])

    @unittest.mock.patch.object(v, 'run_eval', in_process)
    def test_command_engines_are_scored_and_gated(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            data = directory / 'corpus'
            data.mkdir()
            corpus(data, [('a', 'Hello world\nsecond line here', 'eng', 'clean'),
                          ('b', 'Привіт світ', 'ukr', 'cyrillic')])
            truth_dir = data / 'truth'
            echo = f'{shlex.quote(sys.executable)} -c "import sys,pathlib;p=pathlib.Path(sys.argv[1]);print((pathlib.Path(sys.argv[2])/(p.stem+chr(46)+chr(116)+chr(120)+chr(116))).read_text())" {{image}} {shlex.quote(str(truth_dir))}'
            garbage = f'{shlex.quote(sys.executable)} -c "print(chr(120)*5)" {{image}}'
            failing = f'{shlex.quote(sys.executable)} -c "import sys;sys.exit(3)"'
            out = directory / 'out'
            common = ['--corpus', str(data), '--engines', '', '--reference', 'ref', '--out', str(out),
                      '--baseline', str(directory / 'baseline.json'), '--timeout', '30']
            argv = common + ['--command-engine', f'ref={echo}', '--command-engine', f'bad={garbage}',
                             '--command-engine', f'dead={failing}']
            self.assertEqual(v.main(argv + ['--write-baseline']), 0)
            summary = json.loads((out / 'summary.json').read_text())
            self.assertEqual(summary['slices']['ref']['clean']['cer'], 0)
            self.assertFalse(summary['candidate_verdicts']['bad']['passed'])
            self.assertEqual(summary['cases'][0]['engines']['dead']['status'], 'error')
            self.assertEqual(summary['cases'][0]['engines']['dead']['scores']['cer'], 1.0)
            # Baseline gate passes against itself; candidate failures only fail on request.
            self.assertEqual(v.main(argv), 0)
            self.assertEqual(v.main(argv + ['--require-candidates']), 1)
            # A reference regression fails the run.
            self.assertEqual(v.main(common + ['--command-engine', f'ref={garbage}']), 1)
            summary = json.loads((out / 'summary.json').read_text())
            self.assertFalse(summary['baseline_gate']['passed'])


if __name__ == '__main__':
    unittest.main()
