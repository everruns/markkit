#!/usr/bin/env python3
"""Known-answer right-to-left PDF text-layer eval (Arabic, Hebrew, Persian, Urdu).

    python3 scripts/rtl_corpus.py generate DIR    # write PDFs + truth.json
    python3 scripts/rtl_corpus.py score DIR MK    # MK = path to the mk binary
    python3 scripts/rtl_corpus.py fixture OUT.pdf # small visual-Hebrew fixture

Test-only dependencies: ReportLab, libfribidi (log2vis builds the visual
strings), DejaVu Sans and Noto Naskh Arabic (fonts-noto-core). The case design
follows Blood AnyDoc's evaluation/RTL.md (logical, visual RTL paragraph,
visual LTR paragraph, unshaped visual, isolated words) plus one-run-per-line
visual pages. No reference library takes part in extraction.
"""
import ctypes as c
import json
import pathlib
import subprocess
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


def score(root, mk):
    cases = json.loads((root / 'truth.json').read_text())
    total = ok = flagged = 0
    by = {}
    misses = []
    for c in cases:
        out = subprocess.run([mk, 'extract', '--file', str(root / c['file']), '--json'],
                             capture_output=True, text=True, check=True)
        j = json.loads(out.stdout)
        got = [l.strip() for l in j['markdown'].split('\n') if l.strip()]
        warn = any(w['code'] == 'pdf_rtl_uncertain' for w in j.get('warnings', []))
        flagged += warn
        kind = c['file'].split('-', 1)[1].removesuffix('.pdf')
        for i, e in enumerate(c['lines']):
            g = got[i] if i < len(got) else ''
            total += 1
            hit = g == e
            ok += hit
            b = by.setdefault(kind, [0, 0])
            b[0] += hit
            b[1] += 1
            if not hit:
                misses.append((c['file'], e, g, warn))
    print('| Source | Exact lines |\n| --- | ---: |')
    for k, (h, n) in sorted(by.items()):
        print(f'| {k} | {h}/{n} |')
    print(f'| **Total** | **{ok}/{total}** |\n\n{flagged} of {len(cases)} files carry `pdf_rtl_uncertain`.')
    for f, e, g, w in misses:
        print(f'- miss {f}: expected `{e}`, got `{g}`' + (' (flagged)' if w else ''))


def fixture(out):
    write(out, [visual('שלום עולם', True)], per_glyph=False)


if __name__ == '__main__':
    cmd = sys.argv[1]
    if cmd == 'generate':
        generate(pathlib.Path(sys.argv[2]))
    elif cmd == 'score':
        score(pathlib.Path(sys.argv[2]), sys.argv[3])
    elif cmd == 'fixture':
        fixture(sys.argv[2])
    else:
        sys.exit(__doc__)
