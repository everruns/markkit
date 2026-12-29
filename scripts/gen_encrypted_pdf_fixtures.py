#!/usr/bin/env python3
"""Generate encrypted PDF fixtures for crates/markkit/tests/pdf_encrypted.rs.

Independent encryptor (pypdf) so the tests check markkit's decryption against
another implementation, not a round trip of its own code.

    python3 -m pip install 'pypdf>=6' cryptography
    python3 scripts/gen_encrypted_pdf_fixtures.py

Fixtures are committed; re-run only to change them.
"""

import sys
import zlib
from pathlib import Path

from pypdf import PdfWriter
from pypdf.generic import DecodedStreamObject, DictionaryObject, NameObject, NumberObject, StreamObject

OUT = Path(__file__).resolve().parent.parent / "crates/markkit/tests/fixtures/pdf-encrypted"
TEXT = "Encrypted hello"


def page_writer(text: str) -> PdfWriter:
    w = PdfWriter()
    page = w.add_blank_page(612, 792)
    font = DictionaryObject(
        {
            NameObject("/Type"): NameObject("/Font"),
            NameObject("/Subtype"): NameObject("/Type1"),
            NameObject("/BaseFont"): NameObject("/Helvetica"),
        }
    )
    page[NameObject("/Resources")] = DictionaryObject(
        {NameObject("/Font"): DictionaryObject({NameObject("/F1"): w._add_object(font)})}
    )
    content = DecodedStreamObject()
    content.set_data(f"BT /F1 12 Tf 72 700 Td ({text}) Tj ET".encode())
    page[NameObject("/Contents")] = w._add_object(content)
    w.add_metadata({"/Title": "Encrypted title"})
    return w


def objstm_bomb(w: PdfWriter) -> None:
    """Unreferenced object stream that inflates to 2 MiB once decrypted."""
    s = StreamObject()
    s._data = zlib.compress(b"0" * (2 * 1024 * 1024), 9)
    s[NameObject("/Type")] = NameObject("/ObjStm")
    s[NameObject("/N")] = NumberObject(1)
    s[NameObject("/First")] = NumberObject(4)
    s[NameObject("/Filter")] = NameObject("/FlateDecode")
    w._add_object(s)


def write(name: str, algorithm: str, user: str = "", owner: str = "owner", bomb: bool = False) -> None:
    w = page_writer(TEXT)
    if bomb:
        objstm_bomb(w)
    w.encrypt(user_password=user, owner_password=owner, algorithm=algorithm)
    with open(OUT / name, "wb") as f:
        w.write(f)


def main() -> int:
    OUT.mkdir(parents=True, exist_ok=True)
    for algorithm, stem in [
        ("RC4-40", "rc4-40"),
        ("RC4-128", "rc4-128"),
        ("AES-128", "aes-128"),
        ("AES-256-R5", "aes-256-r5"),
        ("AES-256", "aes-256"),
    ]:
        write(f"{stem}.pdf", algorithm)
        write(f"{stem}-user.pdf", algorithm, user="secret")
    write("rc4-128-bomb.pdf", "RC4-128", bomb=True)
    write("aes-256-bomb.pdf", "AES-256", bomb=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
