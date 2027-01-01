#!/usr/bin/env python3
"""OCR verification: the `ocr` mira eval plus its gates (pinned corpus, ground truth, CER/WER).

    python3 benchmarks/study/ocr.py --engines tesseract          # CI: baseline gate
    python3 benchmarks/study/ocr.py --engines tesseract,ocrs     # + candidate verdicts
    python3 benchmarks/study/ocr.py --command-engine 'x=my-ocr {image} {language}'

Decisions:
- The eval (`ocr_eval`, registered in study.py) is a mira eval like every
  other suite: OCR engines are targets, corpus pages are samples, CER / WER /
  reading order are scorers, time is the shared process timing (timing.py).
  This file's `main` is the gate: it runs `mira run --evals ocr`, then applies
  the gates below to the report, as run.py does for the public corpora.
- Tesseract is the reference engine. Every other engine is a candidate and is
  adopted only when it matches the reference on every slice within tolerance
  (knowledge/operations/eval.md, "OCR verification pipeline").
- Two gates. The baseline gate pins the reference engine's per-case scores
  (crates/markkit-eval/data/ocr/baseline.json) so Markkit's OCR path cannot
  silently regress; it fails the run. The candidate gate compares each candidate
  with the reference per slice; it is reported, and fails the run only with
  --require-candidates (adoption decisions).
- Engines are pluggable. Built-in engines run the release `markkit` CLI on a
  PDF built from the page PNG, so rendering, limits, layout and Markdown are the
  production path. `--command-engine name=CMD` runs any external recognizer on
  the page PNG ({image} {pdf} {language} {rotate} placeholders) and scores its
  plain-text stdout, for out-of-tree candidates before they are integrated.
- An engine that cannot handle a case (unsupported language, error, timeout,
  invalid geometry) scores CER/WER 1 for it: a candidate must cover every slice.
- Engines are selected by environment for the study: MARKKIT_OCR_BIN (CLI built
  with pdf-ocr or pdf-ocr-ocrs), MARKKIT_OCR_ENGINES (comma list of built-in
  engines), MARKKIT_OCR_COMMANDS (JSON {name: template}), MARKKIT_OCR_MODELS.
- Stdlib only: the PDF wrapper embeds the PNG IDAT stream with a PNG predictor
  (the common scanner encoding), so no imaging library is needed.
"""
import argparse
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import statistics
import struct
import subprocess
import sys
import unicodedata
import zlib

import timing

ROOT = Path(__file__).resolve().parents[2]
STUDY = Path(__file__).resolve().parent
CORPUS = ROOT / 'crates/markkit-eval/data/ocr'
TOLERANCE = dict(cer=0.01, wer=0.02, order=0.02)
BASELINE_TOLERANCE = dict(cer=0.02, wer=0.03, order=0.05)
MAX_PNG_BYTES = 8 << 20
OCRS_LANGUAGES = {'eng'}


def sha256(data):
    import hashlib
    return hashlib.sha256(data).hexdigest()


def safe_path(base, relative):
    path = (base / relative).resolve()
    if base.resolve() not in path.parents:
        raise ValueError(f'path escapes corpus: {relative}')
    return path


def load_manifest(corpus):
    manifest = json.loads((corpus / 'manifest.json').read_text(encoding='utf-8'))
    if manifest.get('version') != 1:
        raise ValueError('unsupported OCR manifest version')
    cases, seen = [], set()
    for entry in manifest['cases']:
        if entry['id'] in seen:
            raise ValueError(f"duplicate case id {entry['id']}")
        seen.add(entry['id'])
        if entry['rotate'] not in (0, 90, 180, 270):
            raise ValueError(f"{entry['id']}: invalid rotation")
        image = safe_path(corpus, entry['image'])
        truth = safe_path(corpus, entry['truth'])
        png, text = image.read_bytes(), truth.read_bytes()
        if sha256(png) != entry['image_sha256']:
            raise ValueError(f"{entry['id']}: page image hash mismatch")
        if sha256(text) != entry['truth_sha256']:
            raise ValueError(f"{entry['id']}: ground truth hash mismatch")
        cases.append(dict(entry, png=png, truth_text=text.decode('utf-8')))
    if not cases:
        raise ValueError('empty OCR corpus')
    return cases


def png_to_pdf(png, dpi, rotate=0):
    """Wrap an 8-bit grayscale non-interlaced PNG as a one-page image-only PDF."""
    if len(png) > MAX_PNG_BYTES or png[:8] != b'\x89PNG\r\n\x1a\n':
        raise ValueError('not a bounded PNG')
    position, header, idat = 8, None, []
    while position + 8 <= len(png):
        length, kind = struct.unpack('>I4s', png[position:position + 8])
        data = png[position + 8:position + 8 + length]
        if len(data) != length:
            raise ValueError('truncated PNG chunk')
        if kind == b'IHDR':
            header = struct.unpack('>IIBBBBB', data)
        elif kind == b'IDAT':
            idat.append(data)
        elif kind == b'IEND':
            break
        position += 12 + length
    if header is None or not idat:
        raise ValueError('PNG lacks IHDR or IDAT')
    width, height, depth, color, _, _, interlace = header
    if depth != 8 or color != 0 or interlace != 0 or not (0 < width <= 10000 and 0 < height <= 10000):
        raise ValueError('only 8-bit grayscale non-interlaced PNG pages are supported')
    # Embed IDAT as is: Flate with the PNG predictor, as most scanners write.
    stream = b''.join(idat)
    probe = zlib.decompressobj().decompress(stream, (width + 1) * height + 1)
    if len(probe) != (width + 1) * height:
        raise ValueError('PNG image data has the wrong size')
    page_w, page_h = width * 72 / dpi, height * 72 / dpi
    content = f'q {page_w:.4f} 0 0 {page_h:.4f} 0 0 cm /Im0 Do Q'.encode()
    objects = [
        b'<< /Type /Catalog /Pages 2 0 R >>',
        b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
        (f'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.4f} {page_h:.4f}] /Rotate {rotate} '
         f'/Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>').encode(),
        (f'<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray '
         f'/BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 1 '
         f'/BitsPerComponent 8 /Columns {width} >> /Length {len(stream)} >>\nstream\n').encode() + stream + b'\nendstream',
        f'<< /Length {len(content)} >>\nstream\n'.encode() + content + b'\nendstream',
    ]
    out, offsets = bytearray(b'%PDF-1.7\n%\xe2\xe3\xcf\xd3\n'), []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f'{number} 0 obj\n'.encode() + body + b'\nendobj\n'
    xref = len(out)
    out += f'xref\n0 {len(objects) + 1}\n0000000000 65535 f \n'.encode()
    out += b''.join(f'{offset:010d} 00000 n \n'.encode() for offset in offsets)
    out += f'trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n'.encode()
    return bytes(out)


PUNCTUATION = str.maketrans({'\u2018': "'", '\u2019': "'", '\u201c': '"', '\u201d': '"', '\u2013': '-',
                             '\u2014': '-', '\u2212': '-', '\u00a0': ' ', '|': ' ', '\t': ' '})


def strip_markdown(text):
    lines = []
    for line in text.split('\n'):
        stripped = line.strip()
        if stripped.startswith('#'):
            stripped = stripped.lstrip('#').strip()
        if stripped.replace('|', '').replace('-', '').replace(':', '').strip() == '' and '---' in stripped:
            continue
        stripped = stripped.replace('<br>', ' ').replace('**', '')
        # Markdown escapes of punctuation (\. \- \# ...).
        out, index = [], 0
        while index < len(stripped):
            if stripped[index] == '\\' and index + 1 < len(stripped) and not stripped[index + 1].isalnum():
                index += 1
            out.append(stripped[index])
            index += 1
        lines.append(''.join(out))
    return '\n'.join(lines)


def is_cjk(language):
    return language.split('+')[0] in {'chi_sim', 'chi_tra', 'jpn', 'kor'}


def normalize(text, language):
    text = unicodedata.normalize('NFKC', text).translate(PUNCTUATION)
    if is_cjk(language):
        # Tesseract and Markdown insert spaces between CJK glyphs; spacing is
        # not meaningful for CER here.
        return ''.join(text.split())
    return ' '.join(text.split())


def edit_distance(left, right):
    if len(left) < len(right):
        left, right = right, left
    previous = list(range(len(right) + 1))
    for i, a in enumerate(left, 1):
        current = [i]
        for j, b in enumerate(right, 1):
            current.append(min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + (a != b)))
        previous = current
    return previous[-1]


def reading_order(truth_lines, hypothesis, language):
    """Fraction of located ground-truth lines that appear in reading order.

    Each line with at least 8 normalized characters is located at its best
    approximate position in the hypothesis; the score is the longest increasing
    subsequence of positions over all such lines (unlocated lines count as out
    of order), so swapped columns or shuffled table rows lower it.
    """
    import difflib
    positions, total = [], 0
    for line in truth_lines:
        needle = normalize(line, language)
        if len(needle) < 8:
            continue
        total += 1
        match = difflib.SequenceMatcher(None, hypothesis, needle, autojunk=False).find_longest_match(
            0, len(hypothesis), 0, len(needle))
        if match.size >= max(4, len(needle) // 3):
            positions.append(match.a - match.b)
    if not total:
        return None
    tails = []
    for value in positions:
        low, high = 0, len(tails)
        while low < high:
            mid = (low + high) // 2
            if tails[mid] < value:
                low = mid + 1
            else:
                high = mid
        tails[low:low + 1] = [value]
    return len(tails) / total


def score(truth_text, hypothesis_text, language):
    truth, hypothesis = normalize(truth_text, language), normalize(strip_markdown(hypothesis_text), language)
    cer = min(1.0, edit_distance(truth, hypothesis) / max(1, len(truth)))
    if is_cjk(language):
        wer = None
    else:
        words = truth.split()
        wer = min(1.0, edit_distance(words, hypothesis.split()) / max(1, len(words)))
    return dict(cer=round(cer, 5), wer=None if wer is None else round(wer, 5),
                reading_order=_round(reading_order(truth_text.split('\n'), hypothesis, language)),
                truth_chars=len(truth), hypothesis_chars=len(hypothesis))


def _round(value):
    return None if value is None else round(value, 5)


FAILED_SCORE = dict(cer=1.0, wer=1.0, reading_order=0.0)
THREAD_ENV = dict(OMP_THREAD_LIMIT='1', RTEN_NUM_THREADS='1', RAYON_NUM_THREADS='1')
WORK = ROOT / 'target/ocr-verify/pages'


class MarkkitEngine:
    def __init__(self, name, binary, models, timeout):
        self.name, self.binary, self.models, self.timeout = name, binary, models, timeout

    def describe(self):
        return dict(kind='markkit-cli', backend=self.name, binary_sha256=sha256(Path(self.binary).read_bytes()))

    def supports(self, case):
        return self.name != 'ocrs' or case['language'] in OCRS_LANGUAGES

    def command(self, files, case):
        command = [self.binary, 'extract', '--file', str(files['pdf']), '--ocr', '--ocr-backend', self.name,
                   '--ocr-language', case['language'], '--timeout', str(self.timeout), '--json', '--layout']
        if self.name == 'ocrs':
            command += ['--ocr-detection-model', str((self.models / 'text-detection.onnx').resolve()),
                        '--ocr-recognition-model', str((self.models / 'text-recognition.onnx').resolve())]
        return command

    def env(self, base):
        # Pure-Rust backends must not reach any external helper.
        return dict(base, PATH='') if self.name != 'tesseract' else base

    def parse(self, stdout):
        from ocr_engines import geometry
        document = json.loads(stdout)
        return document['markdown'], geometry(document)


class CommandEngine:
    def __init__(self, name, template, timeout):
        self.name, self.template, self.timeout = name, template, timeout

    def describe(self):
        return dict(kind='command', template=self.template, geometry='not checked (plain text output)')

    def supports(self, case):
        return True

    def command(self, files, case):
        values = dict(image=str(files['png']), pdf=str(files['pdf']), language=case['language'], rotate=str(case['rotate']))
        return [part.format(**values) for part in shlex.split(self.template)]

    def env(self, base):
        return base

    def parse(self, stdout):
        return stdout, None


def engines_from_env(env=os.environ):
    timeout = int(env.get('MARKKIT_OCR_TIMEOUT', '120'))
    models = Path(env.get('MARKKIT_OCR_MODELS', ROOT / 'target/ocr-models'))
    engines = {}
    for name in filter(None, env.get('MARKKIT_OCR_ENGINES', '').split(',')):
        engines[name] = MarkkitEngine(name, env['MARKKIT_OCR_BIN'], models, timeout)
    for name, template in json.loads(env.get('MARKKIT_OCR_COMMANDS', '{}')).items():
        engines[name] = CommandEngine(name, template, timeout)
    return engines


def case_files(case):
    WORK.mkdir(parents=True, exist_ok=True)
    files = dict(png=WORK / f"{case['id']}.png", pdf=WORK / f"{case['id']}.pdf")
    files['png'].write_bytes(case['png'])
    files['pdf'].write_bytes(png_to_pdf(case['png'], case['dpi'], case['rotate']))
    return files


def ocr_eval(mira, env=os.environ):
    """The `ocr` mira eval: OCR engines × pinned pages; CER, WER and reading order scorers."""
    engines = engines_from_env(env)
    corpus = Path(env.get('MARKKIT_OCR_CORPUS', CORPUS))
    cases = {case['id']: case for case in load_manifest(corpus)}
    thread_env = dict(os.environ, **THREAD_ENV)
    runs = timing.runs_from_env(env)

    def subject(sample, cx):
        case, engine = cases[sample.id], engines[cx.target]
        meta = dict(engine=cx.target, slice=case['slice'], category=case['slice'], format='pdf',
                    language=case['language'])
        if not engine.supports(case):
            return mira.transcript(error=f"{engine.name} does not support {case['language']}",
                                   error_kind='subject', metadata=dict(meta, unsupported=True))
        result = timing.run_process(engine.command(case_files(case), case), engine.timeout + 30, runs=runs,
                                    env=engine.env(thread_env))
        if 'error' in result:
            return mira.transcript(error=result['error'], error_kind='subject', metadata=meta)
        try:
            text, geometry = engine.parse(result['output'])
        except (ValueError, KeyError, AssertionError) as error:
            return mira.transcript(error=f'invalid output: {type(error).__name__}: {error}'[:300],
                                   error_kind='subject', metadata=meta)
        metrics = dict(result['metrics'], **{f'ocr_{k}': v for k, v in score(case['truth_text'], text, case['language']).items()
                                             if v is not None})
        if geometry:
            metrics['geometry_words'] = float(geometry['words'])
        return mira.transcript(text, timing=mira.Timing(duration_ms=int(metrics['time_ms'])), metrics=metrics,
                               metadata=meta)

    def scorer(name, lower_is_better):
        def grade(_sample, transcript):
            value = (transcript.metrics or {}).get(f'ocr_{name}')
            if transcript.error:
                # Any failure, unsupported language included, costs the engine the whole case.
                value = FAILED_SCORE[name]
                return mira.make_score(name, value, True, f'scored {value}: {transcript.error}'[:200])
            if value is None:
                return mira.make_score(name, 0, False, 'not applicable', na=True)
            return mira.make_score(name, value, True, 'continuous; ocr.py gates baseline and candidates')
        return mira.scorer(name, grade)

    def succeeded(_sample, transcript):
        ok = transcript.error is None
        return mira.make_score('succeeded', 1.0 if ok else 0.0, True, 'converted' if ok else str(transcript.error)[:200])

    return mira.Eval(name='ocr', subject=subject,
                     samples=[mira.Sample(c['id'], tags=[c['slice'], c['language']],
                                          metadata=dict(slice=c['slice'], language=c['language']))
                              for c in cases.values()],
                     targets=[mira.target(name) for name in engines],
                     scorers=[mira.scorer('succeeded', succeeded), scorer('cer', True), scorer('wer', True),
                              scorer('reading_order', False)],
                     metadata=dict(timing='process', headline='cer'))


def report_results(report, cases):
    """Mira report -> the per-case rows the gates read: {id, slice, language, engines: {name: outcome}}."""
    rows = {c['id']: dict(id=c['id'], slice=c['slice'], language=c['language'], image_sha256=c['image_sha256'],
                          engines={}) for c in cases}
    for case in report.get('cases', []):
        if case.get('eval') != 'ocr' or case.get('sample') not in rows:
            continue
        transcript = case.get('transcript') or {}
        metrics = transcript.get('metrics') or {}
        if transcript.get('error'):
            status = 'unsupported' if (transcript.get('metadata') or {}).get('unsupported') else 'error'
            outcome = dict(status=status, scores=dict(FAILED_SCORE), error=transcript['error'])
        else:
            outcome = dict(status='ok', scores=dict(cer=metrics.get('ocr_cer'), wer=metrics.get('ocr_wer'),
                                                     reading_order=metrics.get('ocr_reading_order')),
                           median_seconds=round(metrics.get('time_ms', 0) / 1e3, 4),
                           peak_rss_bytes=metrics.get('peak_rss_bytes'))
        rows[case['sample']]['engines'][case['target']] = outcome
    return list(rows.values())


def slice_means(results, engine):
    slices = {}
    for case in results:
        slices.setdefault(case['slice'], []).append(case['engines'][engine]['scores'])
    def mean(rows, key):
        values = [row[key] for row in rows if row.get(key) is not None]
        return round(statistics.mean(values), 5) if values else None
    return {name: dict(cases=len(rows), cer=mean(rows, 'cer'), wer=mean(rows, 'wer'),
                       reading_order=mean(rows, 'reading_order')) for name, rows in sorted(slices.items())}


def compare(candidate, reference, tolerance):
    """Per-slice gate: candidate must not be worse than reference beyond tolerance."""
    failures = []
    for name, ref in reference.items():
        cand = candidate.get(name)
        if cand is None:
            failures.append(f'{name}: missing')
            continue
        if cand['cer'] > ref['cer'] + tolerance['cer']:
            failures.append(f"{name}: CER {cand['cer']:.4f} > reference {ref['cer']:.4f} + {tolerance['cer']}")
        if ref['wer'] is not None and (cand['wer'] is None or cand['wer'] > ref['wer'] + tolerance['wer']):
            failures.append(f"{name}: WER {cand['wer']} > reference {ref['wer']:.4f} + {tolerance['wer']}")
        if ref['reading_order'] is not None and (cand['reading_order'] or 0) < ref['reading_order'] - tolerance['order']:
            failures.append(f"{name}: reading order {cand['reading_order']} < reference {ref['reading_order']:.4f} - {tolerance['order']}")
    return failures


def baseline_failures(results, engine, baseline, tolerance):
    failures, expected = [], baseline['cases']
    actual = {case['id']: case['engines'][engine] for case in results if engine in case['engines']}
    if set(actual) != set(expected):
        failures.append(f'baseline covers {sorted(expected)}, run covers {sorted(actual)}')
    for case_id, base in sorted(expected.items()):
        got = actual.get(case_id)
        if got is None:
            continue
        if got['status'] != 'ok':
            failures.append(f"{case_id}: {got['status']}: {got.get('error')}")
            continue
        scores = got['scores']
        if scores['cer'] > base['cer'] + tolerance['cer']:
            failures.append(f"{case_id}: CER {scores['cer']:.4f} > baseline {base['cer']:.4f} + {tolerance['cer']}")
        if base['wer'] is not None and scores['wer'] > base['wer'] + tolerance['wer']:
            failures.append(f"{case_id}: WER {scores['wer']:.4f} > baseline {base['wer']:.4f} + {tolerance['wer']}")
        if base['reading_order'] is not None and scores['reading_order'] < base['reading_order'] - tolerance['order']:
            failures.append(f"{case_id}: reading order {scores['reading_order']:.4f} < baseline {base['reading_order']:.4f} - {tolerance['order']}")
    return failures


def build_cli(features):
    subprocess.run(['cargo', 'build', '--locked', '--release', '-p', 'markkit-cli', '--features', features], cwd=ROOT, check=True)
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--format-version', '1', '--no-deps'], cwd=ROOT))
    return str(Path(metadata['target_directory']) / 'release/mk')


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--corpus', type=Path, default=CORPUS)
    parser.add_argument('--engines', default='tesseract', help='comma list of built-in engines: tesseract, ocrs')
    parser.add_argument('--command-engine', action='append', default=[], metavar='NAME=CMD',
                        help='external candidate; CMD placeholders {image} {pdf} {language} {rotate}; prints text')
    parser.add_argument('--reference', default='tesseract')
    parser.add_argument('--binary', help='prebuilt markkit CLI (skips cargo build)')
    parser.add_argument('--models', type=Path, default=ROOT / 'target/ocr-models')
    parser.add_argument('--baseline', type=Path, default=CORPUS / 'baseline.json')
    parser.add_argument('--write-baseline', action='store_true', help='record the reference scores as the new baseline')
    parser.add_argument('--require-candidates', action='store_true', help='fail when any candidate misses the gate')
    parser.add_argument('--cases', help='comma list of case ids (default: all)')
    parser.add_argument('--runs', type=int, default=1, help='timed fresh-process runs per case after one warm-up')
    parser.add_argument('--timeout', type=int, default=120)
    parser.add_argument('--mira', default=str(ROOT / 'target/public-benchmarks/bin/mira'))
    parser.add_argument('--out', type=Path, default=ROOT / 'target/ocr-verify')
    args = parser.parse_args(argv)
    if args.runs < 1 or args.timeout < 1:
        parser.error('--runs and --timeout must be positive')
    args.engine_names = [name for name in args.engines.split(',') if name]
    for name in args.engine_names:
        if name not in ('tesseract', 'ocrs'):
            parser.error(f'unknown built-in engine {name}')
    args.commands = {}
    for item in args.command_engine:
        name, sep, template = item.partition('=')
        if not sep or not name or not template:
            parser.error('--command-engine needs NAME=CMD')
        if name in args.commands:
            parser.error('engine names must be unique')
        args.commands[name] = template
    names = args.engine_names + list(args.commands)
    if len(set(names)) != len(names):
        parser.error('engine names must be unique')
    if args.reference not in names:
        parser.error('--reference must be one of the selected engines')
    return args


def study_env(args, binary):
    env = dict(os.environ, MARKKIT_OCR_ENGINES=','.join(args.engine_names), MARKKIT_OCR_MODELS=str(args.models),
               MARKKIT_OCR_COMMANDS=json.dumps(args.commands), MARKKIT_OCR_TIMEOUT=str(args.timeout),
               MARKKIT_BENCH_RUNS=str(args.runs), MARKKIT_OCR_CORPUS=str(args.corpus))
    if binary:
        env['MARKKIT_OCR_BIN'] = binary
    # Only the OCR eval: no public corpora, no Wasm engines.
    for key in ('BLOOD_DIR', 'ANYDOC_BIN', 'MARKKIT_WASM_OZ', 'MARKKIT_WASM_O3', 'MARKKIT_RTL_DIR'):
        env.pop(key, None)
    env['MARKKIT_PUBLIC_MANIFEST'] = str(args.out / 'no-public-corpus.json')
    return env


def run_eval(args, cases, env):
    """Run `mira run --evals ocr` over the study; returns the JSON report."""
    mira_bin = args.mira if Path(args.mira).exists() else (shutil.which('mira') or args.mira)
    command = [mira_bin, 'run', '--study-python', 'benchmarks/study/study.py', '--evals', 'ocr',
               '--max-concurrent', '1', '--max-retries', '0', '--timeout', str(args.timeout + 60),
               '--group-by', 'category', '--format', 'json', '--out', str(args.out / 'mira.json')]
    if args.cases:
        command += ['--samples', ','.join(c['id'] for c in cases)]
    print('$', ' '.join(command), flush=True)
    (args.out / 'mira.json').unlink(missing_ok=True)
    subprocess.run(command, cwd=ROOT, env=env)
    if not (args.out / 'mira.json').exists():
        raise SystemExit('mira wrote no report')
    return json.loads((args.out / 'mira.json').read_text())


def main(argv=None):
    args = parse_args(argv)
    cases = load_manifest(args.corpus)
    if args.cases:
        wanted = set(args.cases.split(','))
        unknown = wanted - {case['id'] for case in cases}
        if unknown:
            raise SystemExit(f'unknown cases: {sorted(unknown)}')
        cases = [case for case in cases if case['id'] in wanted]
    if args.write_baseline and args.cases:
        raise SystemExit('--write-baseline needs the full corpus')
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / 'summary.json').unlink(missing_ok=True)
    binary = None
    if args.engine_names:
        binary = args.binary or build_cli('pdf-ocr-ocrs' if 'ocrs' in args.engine_names else 'pdf-ocr')
    report = run_eval(args, cases, study_env(args, binary))
    results = report_results(report, cases)
    engine_names = names = args.engine_names + list(args.commands)  # noqa: F841
    missing = [(row['id'], name) for row in results for name in names if name not in row['engines']]
    if missing:
        raise SystemExit(f'mira report lacks cases: {missing[:5]}')
    for row in results:
        for name in engine_names:
            outcome = row['engines'][name]
            s = outcome['scores']
            print(f"{row['id']:<14} {name:<10} {outcome['status']:<11} CER {s['cer']:.4f} "
                  f"WER {s['wer'] if s['wer'] is not None else '  n/a'} order {s['reading_order']}", flush=True)
    slices = {name: slice_means(results, name) for name in engine_names}
    verdicts = {}
    for name in engine_names:
        if name != args.reference:
            failures = compare(slices[name], slices[args.reference], TOLERANCE)
            verdicts[name] = dict(passed=not failures, failures=failures)
    baseline_result = None
    if args.write_baseline:
        bad = [row['id'] for row in results if row['engines'][args.reference]['status'] != 'ok']
        if bad:
            raise SystemExit(f'reference failed on {bad}; not writing baseline')
        baseline = dict(reference=args.reference, tolerance=BASELINE_TOLERANCE, tesseract=_tesseract_version(),
                        cases={row['id']: {k: row['engines'][args.reference]['scores'][k]
                                           for k in ('cer', 'wer', 'reading_order')} for row in results})
        args.baseline.write_text(json.dumps(baseline, indent=2) + '\n')
    elif args.baseline.exists():
        baseline = json.loads(args.baseline.read_text())
        if baseline['reference'] == args.reference:
            if args.cases:
                baseline['cases'] = {k: v for k, v in baseline['cases'].items() if k in {c['id'] for c in cases}}
            failures = baseline_failures(results, args.reference, baseline, BASELINE_TOLERANCE)
            baseline_result = dict(passed=not failures, failures=failures)
    summary = dict(
        scope='Synthetic pinned OCR corpus with authored ground truth; reference engine vs candidates.',
        source_revision=_git('rev-parse', 'HEAD'), source_dirty=bool(_git('status', '--porcelain')),
        platform=platform.platform(), tesseract=_tesseract_version(), reference=args.reference,
        method=dict(eval='mira eval `ocr` (benchmarks/study/study.py)', runs=args.runs, warmups=timing.WARMUP,
                    timeout_seconds=args.timeout, candidate_tolerance=TOLERANCE, baseline_tolerance=BASELINE_TOLERANCE,
                    metrics='CER/WER: edit distance over NFKC, whitespace-collapsed text (CJK: whitespace removed, WER n/a); '
                            'reading order: longest increasing subsequence of located truth lines.',
                    timing='timing.py: fresh process end-to-end including model loading and rendering; scoring outside.',
                    thread_environment=THREAD_ENV),
        engines={name: engine.describe() for name, engine in engines_from_env(study_env(args, binary)).items()},
        baseline_gate=baseline_result, candidate_verdicts=verdicts, slices=slices, cases=results)
    (args.out / 'summary.json').write_text(json.dumps(summary, indent=2, ensure_ascii=False) + '\n')
    print(json.dumps(dict(slices=slices, baseline_gate=baseline_result, candidate_verdicts=verdicts), indent=2))
    failed = baseline_result is not None and not baseline_result['passed']
    if args.require_candidates and any(not v['passed'] for v in verdicts.values()):
        failed = True
    return 1 if failed else 0


def _git(*args):
    try:
        return subprocess.check_output(['git', *args], cwd=ROOT, text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def _tesseract_version():
    try:
        return subprocess.check_output(['tesseract', '--version'], text=True, stderr=subprocess.STDOUT).splitlines()[0]
    except (OSError, subprocess.CalledProcessError):
        return None


if __name__ == '__main__':
    sys.exit(main())
