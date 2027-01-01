#!/usr/bin/env python3
"""Generate the synthetic OCR verification corpus from authored ground truth.

Decision: the corpus is synthetic. Every page is rendered from the authored text
in crates/markkit-eval/data/ocr/truth/, so ground truth is exact and the corpus
carries no third-party content license. Degradations (noise, blur, skew, low
DPI, small type, rotation) are deterministic (seeded) so one command rebuilds
the corpus. The committed PNG hashes in manifest.json are the pin: a Pillow or
font upgrade can change pixels, so regeneration is a deliberate, reviewed act
(`--write`), never a CI step. Default mode only checks that the committed files
match the manifest. Needs Pillow and the system fonts named in FONTS.
"""
import argparse
import hashlib
import json
from pathlib import Path
import random
import sys

ROOT = Path(__file__).resolve().parent.parent
CORPUS = ROOT / 'crates/markkit-eval/data/ocr'

FONTS = {
    'serif': '/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf',
    'serif-bold': '/usr/share/fonts/truetype/dejavu/DejaVuSerif-Bold.ttf',
    'sans': '/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf',
    'sans-bold': '/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf',
    'dejavu-sans': '/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf',
    'dejavu-sans-bold': '/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf',
    'cjk': '/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc',
}

# One case per slice keeps the PR run fast; slices are the gate unit, so more
# cases per slice can be added later without changing the harness.
CASES = [
    dict(id='clean-serif', slice='clean', language='eng', font='serif', pt=11, dpi=150),
    dict(id='clean-sans', slice='clean', language='eng', font='sans', pt=11, dpi=150),
    dict(id='noisy-scan', slice='noisy', language='eng', font='serif', pt=11, dpi=150, noise=0.012, blur=0.9, paper=232),
    dict(id='skewed-scan', slice='skewed', language='eng', font='serif', pt=11, dpi=150, skew=2.5, noise=0.004, blur=0.6, paper=240),
    dict(id='rotated-page', slice='rotated', language='eng', font='sans', pt=11, dpi=150, rotate=90),
    dict(id='two-column', slice='multi-column', language='eng', font='serif', pt=10, dpi=150, columns=2),
    dict(id='table', slice='table', language='eng', font='sans', pt=11, dpi=150, table=True),
    dict(id='small-font', slice='small-font', language='eng', font='sans', pt=6.5, dpi=200, landscape=True),
    dict(id='low-dpi', slice='low-dpi', language='eng', font='serif', pt=11, dpi=75),
    dict(id='cyrillic-ukr', slice='cyrillic', language='ukr', font='dejavu-sans', pt=11, dpi=150),
    dict(id='cjk-chi-sim', slice='cjk', language='chi_sim', font='cjk', pt=12, dpi=150),
]


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def truth_lines(case):
    return (CORPUS / 'truth' / f"{case['id']}.txt").read_text(encoding='utf-8').rstrip('\n').split('\n')


def render(case):
    from PIL import Image, ImageDraw, ImageFilter, ImageFont
    dpi = case['dpi']
    width, height = int(8.5 * dpi), int(11 * dpi)
    if case.get('landscape'):
        width, height = height, width
    px = round(case['pt'] * dpi / 72)
    body = ImageFont.truetype(FONTS[case['font']], px)
    bold_name = case['font'] + '-bold'
    title = ImageFont.truetype(FONTS.get(bold_name, FONTS[case['font']]), round(px * 1.4))
    image = Image.new('L', (width, height), 255)
    draw = ImageDraw.Draw(image)
    margin, leading = int(0.75 * dpi), round(px * 1.45)
    lines = truth_lines(case)
    y = margin

    def text(x, y, value, font):
        draw.text((x, y), value, font=font, fill=20)
        right = x + draw.textlength(value, font=font)
        if right > width - margin // 2 or y + leading > height - margin // 2:
            raise ValueError(f"{case['id']}: text does not fit the page: {value!r}")

    text(margin, y, lines[0], title)
    y += round(leading * 2)
    rest = lines[2:]
    if case.get('table'):
        y = draw_table(draw, rest, margin, y, width, px, leading, body, text)
    elif case.get('columns'):
        paragraphs = '\n'.join(rest).split('\n\n')
        half = len(paragraphs) // 2
        gutter = int(0.4 * dpi)
        column_width = (width - 2 * margin - gutter) // 2
        for index, group in enumerate([paragraphs[:half], paragraphs[half:]]):
            x, cy = margin + index * (column_width + gutter), y
            for line in '\n\n'.join(group).split('\n'):
                if line:
                    text(x, cy, line, body)
                    if draw.textlength(line, font=body) > column_width:
                        raise ValueError(f"{case['id']}: column overflow: {line!r}")
                cy += leading
    else:
        for line in rest:
            if line:
                text(margin, y, line, body)
            y += leading
    rng = random.Random(case['id'])
    if case.get('skew'):
        image = image.rotate(case['skew'], resample=Image.BICUBIC, expand=False, fillcolor=255)
    if case.get('paper'):
        image = image.point(lambda v: round(case['paper'] * v / 255))
    if case.get('noise'):
        pixels = image.load()
        for _ in range(int(width * height * case['noise'])):
            x, y = rng.randrange(width), rng.randrange(height)
            pixels[x, y] = rng.choice((30, 60, 250))
    if case.get('blur'):
        image = image.filter(ImageFilter.GaussianBlur(case['blur']))
    if case.get('rotate'):
        # Stored as scanned sideways; the PDF page /Rotate turns it upright.
        image = image.rotate(case['rotate'], expand=True)
    return image


def draw_table(draw, rows, margin, y, width, px, leading, font, text):
    rows = [r.split('\t') for r in rows]
    header, body_rows, after = rows[0], [], []
    for row in rows[1:]:
        (after if after or row == [''] else body_rows).append(row)
    cells = [header] + body_rows
    column_width = min(int(1.6 * px * 6), (width - 2 * margin) // len(header))
    row_height = round(leading * 1.6)
    top = y
    for r, row in enumerate(cells):
        for c, value in enumerate(row):
            text(margin + c * column_width + px // 2, y + (row_height - px) // 2, value, font)
        y += row_height
    for r in range(len(cells) + 1):
        draw.line([(margin, top + r * row_height), (margin + len(header) * column_width, top + r * row_height)], fill=40, width=2)
    for c in range(len(header) + 1):
        draw.line([(margin + c * column_width, top), (margin + c * column_width, y)], fill=40, width=2)
    y += leading
    for row in after:
        if row != ['']:
            text(margin, y, row[0], font)
        y += leading
    return y


def manifest_entry(case, png):
    truth = (CORPUS / 'truth' / f"{case['id']}.txt").read_bytes()
    return dict(id=case['id'], slice=case['slice'], language=case['language'], image=f"pages/{case['id']}.png",
                image_sha256=sha256(png), dpi=case['dpi'], rotate=case.get('rotate', 0),
                truth=f"truth/{case['id']}.txt", truth_sha256=sha256(truth),
                font=Path(FONTS[case['font']]).name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--write', action='store_true', help='re-render pages and rewrite manifest.json')
    args = parser.parse_args()
    manifest_path = CORPUS / 'manifest.json'
    if not args.write:
        sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'benchmarks/study'))
        from ocr import load_manifest
        load_manifest(CORPUS)
        print('corpus matches manifest')
        return
    import io
    import PIL
    entries = []
    (CORPUS / 'pages').mkdir(exist_ok=True)
    for case in CASES:
        buffer = io.BytesIO()
        render(case).save(buffer, format='PNG', optimize=True)
        png = buffer.getvalue()
        (CORPUS / 'pages' / f"{case['id']}.png").write_bytes(png)
        entries.append(manifest_entry(case, png))
    manifest = dict(
        version=1,
        description='Synthetic OCR verification corpus rendered from authored ground truth.',
        license='MIT (authored by the markkit project; same license as the repository)',
        generator=dict(script='scripts/ocr_corpus.py', pillow=PIL.__version__,
                       fonts='DejaVu (Bitstream Vera license), Liberation (OFL-1.1), WenQuanYi Zen Hei (GPL-2.0 with font embedding exception); only rendered glyph images are stored, no font files'),
        cases=entries)
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + '\n')
    print(f'wrote {len(entries)} pages')


if __name__ == '__main__':
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    main()
