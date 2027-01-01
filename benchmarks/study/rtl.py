#!/usr/bin/env python3
"""The `pdf_rtl` mira eval: known-answer right-to-left PDF text (Arabic, Hebrew, Persian, Urdu).

    just bench pdf_rtl                                 # generate, then run the eval
    python3 benchmarks/study/rtl.py generate DIR       # write PDFs + truth.json
    python3 benchmarks/study/rtl.py fixture OUT.pdf    # small visual-Hebrew fixture

The eval (registered in study.py when MARKKIT_RTL_DIR names a generated set):
one sample per PDF, target markkit (release `mk extract --json`, shared process
timing), scorer `exact_lines` = share of truth lines extracted exactly; metrics
`lines_exact`, `lines_total` and `rtl_flagged` (the `pdf_rtl_uncertain`
warning). Category = source kind (logical, visual-rtl, unshaped, ...).

Test-only dependencies: ReportLab, libfribidi (log2vis builds the visual
strings), DejaVu Sans and Noto Naskh Arabic (fonts-noto-core). The case design
follows Blood AnyDoc's evaluation/RTL.md (logical, visual RTL paragraph,
visual LTR paragraph, unshaped visual, isolated words) plus one-run-per-line
visual pages. No reference library takes part in extraction.
"""
import ctypes as c
import json
import os
import pathlib
import sys

FONTS = [('Sans', '/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf'),
         ('Naskh', '/usr/share/fonts/truetype/noto/NotoNaskhArabic-Regular.ttf')]

SAMPLES = {
    'ar': ['مرحبا بالعالم', 'السلام عليكم', 'مَرْحَبًا', 'رقم الطلب 12345', 'السعر ١٢٣٫٤٥ ريال',
           'الفاتورة (ABC-123) 2026', 'سؤال؟', 'ملف PDF جديد', 'تاريخ 2026/04/18', 'المبلغ 1,234.50 دولار'],
    'he': ['שלום עולם', 'שָׁלוֹם', 'עברית', 'בדיקה 12345', 'מחיר 12.50 שקלים',
           'חשבונית (ABC-123) 2026', 'מה נשמע?', 'קובץ PDF חדש', 'תאריך 2026/04/18', 'סכום 1,234.50 דולר'],
    'fa': ['سلام دنیا', 'کتاب فارسی', 'خوش آمدید', 'سفارش 12345', 'قیمت ۱۲۳٫۴۵ ریال',
           'شماره (ABC-123) 2026', 'چطوری؟', 'فایل PDF جدید', 'تاریخ 2026/04/18', 'مبلغ 1,234.50 دلار'],
    'ur': ['اردو زبان', 'السلام علیکم', 'خوش آمدید', 'آرڈر 12345', 'قیمت ۱۲۳٫۴۵ روپے',
           'بل (ABC-123) 2026', 'آپ کیسے ہیں؟', 'فائل PDF نئی', 'تاریخ 2026/04/18', 'رقم 1,234.50 روپے'],
}
UNSHAPED = {
    'ar': ['مكتب البريد', 'متى يبدأ العمل؟', 'طلب ٣٤٥', 'قسم الدعم الفني', 'البريد test@example.org'],
    'he': ['רחוב ראשי', 'איזו שעה?', 'הזמנה 345', 'מסמך חדש', 'דואר test@example.org'],
    'fa': ['خانه جدید', 'ساعت چند است؟', 'درخواست ۳۴۵', 'گزارش ماهانه', 'ایمیل test@example.org'],
    'ur': ['صبح بخیر', 'کیا حال ہے؟', 'درخواست ۳۴۵', 'نئی کتاب', 'ای میل test@example.org'],
}
ISOLATED = [('ar', 'كتاب'), ('he', 'עברית'), ('fa', 'ادبیات'), ('ur', 'کتاب')]


def reportlab():
    from reportlab.pdfbase import pdfmetrics
    from reportlab.pdfbase.ttfonts import TTFont
    from reportlab.pdfgen.canvas import Canvas
    for name, path in FONTS:
        pdfmetrics.registerFont(TTFont(name, path))
    return pdfmetrics, Canvas


def visual(text, rtl, unshaped=False):
    lib = c.CDLL('libfribidi.so.0')
    buf = c.c_uint32 * len(text)
    paint = buf()
    idx = (c.c_int * len(text))()
    base = c.c_uint32(0x111 if rtl else 0x110)
    assert lib.fribidi_log2vis(buf(*map(ord, text)), len(text), c.byref(base), paint, None, idx, None)
    if unshaped:
        return ''.join(text[i] for i in idx)
    return ''.join(map(chr, paint)).replace('\ufeff', '')  # unused lam-alef slot


def write(path, painted, per_glyph=True):
    metrics, Canvas = reportlab()
    face = lambda ch: next(f for f, _ in FONTS if metrics.getFont(f).face.charToGlyph.get(ord(ch)))
    doc = Canvas(str(path), invariant=1)
    for i, line in enumerate(painted):
        obj = doc.beginText(36, 780 - 40 * i)
        runs = []  # (font, text): one Tj per glyph, or per font run
        for ch in line:
            f = face(ch)
            if per_glyph or not runs or runs[-1][0] != f:
                runs.append([f, ch])
            else:
                runs[-1][1] += ch
        last = None
        for f, t in runs:
            if f != last:
                obj.setFont(f, 14)
                last = f
            obj.textOut(t)
        doc.drawText(obj)
    doc.save()


def generate(root):
    root.mkdir(parents=True, exist_ok=True)
    cases = []
    def case(name, lines, painted, order, per_glyph=True):
        write(root / name, painted, per_glyph)
        cases.append(dict(file=name, order=order, lines=lines))
    for lang, lines in SAMPLES.items():
        for order in ['logical', 'visual-rtl', 'visual-ltr']:
            exp = ['Item: ' + l + ' / END' if order == 'visual-ltr' else l for l in lines]
            case(f'{lang}-{order}.pdf', exp,
                 [l if order == 'logical' else visual(l, order == 'visual-rtl') for l in exp], order)
        case(f'{lang}-visual-runs.pdf', lines, [visual(l, True) for l in lines], 'visual-rtl', False)
    for lang, lines in UNSHAPED.items():
        case(f'{lang}-unshaped.pdf', lines, [visual(l, True, True) for l in lines], 'visual-rtl')
    for lang, line in ISOLATED:
        for order in ['logical', 'visual-rtl']:
            case(f'{lang}-isolated-{order}.pdf', [line],
                 [line if order == 'logical' else visual(line, True, True)], order)
    (root / 'truth.json').write_text(json.dumps(cases, ensure_ascii=False, indent=1))
    print(f'{len(cases)} files in {root}')


def kind(file_name):
    return file_name.split('-', 1)[1].removesuffix('.pdf')


def grade(expected, markdown):
    """(exact lines, total lines) of `expected` at the same position in `markdown`."""
    got = [line.strip() for line in markdown.split('\n') if line.strip()]
    hits = sum(1 for i, line in enumerate(expected) if i < len(got) and got[i] == line)
    return hits, len(expected)


def rtl_eval(mira, env=os.environ):
    import timing
    root = pathlib.Path(env['MARKKIT_RTL_DIR'])
    mk = env['MARKKIT_BIN']
    cases = {c['file']: c for c in json.loads((root / 'truth.json').read_text())}

    def subject(sample, _cx):
        case = cases[sample.id]
        meta = dict(engine='markkit', format='pdf', category=kind(case['file']), order=case['order'])
        result = timing.run_process([mk, 'extract', '--file', str(root / case['file']), '--json'])
        if 'error' in result:
            return mira.transcript(error=result['error'], error_kind='subject', metadata=meta)
        document = json.loads(result['output'])
        hits, total = grade(case['lines'], document['markdown'])
        flagged = any(w['code'] == 'pdf_rtl_uncertain' for w in document.get('warnings', []))
        metrics = dict(result['metrics'], lines_exact=float(hits), lines_total=float(total), rtl_flagged=float(flagged))
        return mira.transcript(document['markdown'], timing=mira.Timing(duration_ms=int(metrics['time_ms'])),
                               metrics=metrics, metadata=meta)

    def exact(_sample, transcript):
        if transcript.error:
            return mira.make_score('exact_lines', 0.0, False, str(transcript.error)[:200])
        m = transcript.metrics
        flag = ' (flagged pdf_rtl_uncertain)' if m.get('rtl_flagged') else ''
        return mira.make_score('exact_lines', m['lines_exact'] / m['lines_total'], True,
                               f"{m['lines_exact']:.0f}/{m['lines_total']:.0f} lines exact{flag}")

    return mira.Eval(name='pdf_rtl', subject=subject,
                     samples=[mira.Sample(f, tags=[kind(f), f.split('-', 1)[0]],
                                          metadata=dict(category=kind(f), language=f.split('-', 1)[0]))
                              for f in cases],
                     targets=[mira.target('markkit')], scorers=[mira.scorer('exact_lines', exact)],
                     metadata=dict(timing='process', headline='exact_lines'))


def fixture(out):
    write(out, [visual('שלום עולם', True)], per_glyph=False)


if __name__ == '__main__':
    cmd = sys.argv[1]
    if cmd == 'generate':
        generate(pathlib.Path(sys.argv[2]))
    elif cmd == 'fixture':
        fixture(sys.argv[2])
    else:
        sys.exit(__doc__)
