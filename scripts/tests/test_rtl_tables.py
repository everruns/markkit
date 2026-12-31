"""The committed RTL tables match scripts/gen_rtl_tables.py."""
import pathlib
import subprocess
import sys
import unicodedata
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]


class RtlTables(unittest.TestCase):
    @unittest.skipUnless(unicodedata.unidata_version == "15.1.0", "tables are generated from Unicode 15.1")
    def test_generated_tables_are_current(self):
        out = subprocess.run(
            [sys.executable, str(ROOT / "scripts/gen_rtl_tables.py")],
            capture_output=True, text=True, check=True,
        ).stdout
        committed = (ROOT / "crates/markkit/src/pdf/rtl_tables.rs").read_text()
        self.assertEqual(out, committed)


if __name__ == "__main__":
    unittest.main()
