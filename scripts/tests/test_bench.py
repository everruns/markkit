"""Tests for scripts/bench.py: registry, naming, collection, catalog, chart."""
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bench  # noqa: E402


class RegistryTest(unittest.TestCase):
    def test_names_unique_and_safe(self):
        names = [s.name for s in bench.SUITES]
        self.assertEqual(len(names), len(set(names)))
        for name in names:
            self.assertRegex(name, r"^[a-z][a-z0-9-]*$")

    def test_saving_suites_write_to_scratch(self):
        for s in bench.SUITES:
            if s.collect:
                joined = " ".join(" ".join(step) for step in s.steps)
                self.assertIn("{out}", joined, s.name)

    def test_results_dirs_are_registered_suites(self):
        for d in bench.RESULTS.iterdir():
            self.assertIn(d.name, bench.BY_NAME, f"benchmarks/results/{d.name} has no Suite")

    def test_result_names_follow_standard(self):
        for f in bench.RESULTS.glob("*/*"):
            self.assertRegex(f.name, r"^\d{4}-\d{2}-\d{2}(-[A-Za-z0-9._-]+)?\.(json|md|tsv)$", str(f))

    def test_catalog_is_current(self):
        self.assertEqual(bench.main(["catalog", "--check"]), 0)


class NamingTest(unittest.TestCase):
    def test_speed_suite_carries_machine(self):
        s = bench.BY_NAME["native"]
        self.assertEqual(bench.result_stem(s, "2026-12-31", "", "vm-linux-x86_64"), "2026-12-31-vm-linux-x86_64")

    def test_quality_suite_has_no_machine(self):
        s = bench.BY_NAME["anydoc"]
        self.assertEqual(bench.result_stem(s, "2026-12-31", "blood", "vm"), "2026-12-31-blood")

    def test_labels_are_sanitized(self):
        s = bench.BY_NAME["anydoc"]
        self.assertEqual(bench.result_stem(s, "2026-12-31", "../../etc/x y", "vm"), "2026-12-31-etc-x-y")

    def test_label_from_flags(self):
        self.assertEqual(bench.label_for(bench.BY_NAME["anydoc"], ["--blood", "/b"], None), "blood")
        self.assertEqual(bench.label_for(bench.BY_NAME["anydoc"], [], None), "")
        self.assertEqual(bench.label_for(bench.BY_NAME["public"], ["--scope", "dev"], None), "dev")
        self.assertEqual(bench.label_for(bench.BY_NAME["public"], ["--scope=test"], None), "test")
        self.assertEqual(bench.label_for(bench.BY_NAME["public"], ["--scope", "dev"], "x"), "x")

    def test_moniker_is_path_safe(self):
        with mock.patch("socket.gethostname", return_value="../Evil Host.local"):
            m = bench.moniker()
        self.assertRegex(m, r"^[a-z0-9._-]+$")
        self.assertFalse(m.startswith("."))

    def test_run_order_puts_reruns_after_plain_run(self):
        files = [Path("2026-12-31-streaming.json"), Path("2026-12-31.json"), Path("2026-12-30-blood.json")]
        self.assertEqual([f.name for f in sorted(files, key=bench.run_order)],
                         ["2026-12-30-blood.json", "2026-12-31.json", "2026-12-31-streaming.json"])

    def test_expand_appends_args_to_last_step(self):
        steps = (["a", "{out}/x"], ["b"])
        self.assertEqual(bench.expand(steps, Path("/o"), ["--k", "v"]), [["a", "/o/x"], ["b", "--k", "v"]])

    def test_expand_places_args_marker(self):
        steps = (["a", "{args}", "--json", "{out}/r.json"],)
        self.assertEqual(bench.expand(steps, Path("/o"), ["--x"]), [["a", "--x", "--json", "/o/r.json"]])


class CollectTest(unittest.TestCase):
    def test_collect_adds_run_block_and_avoids_overwrite(self):
        suite = bench.BY_NAME["anydoc"]
        with tempfile.TemporaryDirectory() as tmp:
            scratch, dest = Path(tmp, "s"), Path(tmp, "d")
            scratch.mkdir()
            (scratch / "blood-anydoc-2026-12-31.json").write_text(json.dumps({"summary": [], "run": "old"}))
            (scratch / "blood-anydoc-2026-12-31.md").write_text("# r\n")
            run = {"suite": "anydoc"}
            first = bench.collect(suite, scratch, dest, "2026-12-31-blood", run)
            second = bench.collect(suite, scratch, dest, "2026-12-31-blood", run)
            self.assertEqual([p.name for p in first], ["2026-12-31-blood.json", "2026-12-31-blood.md"])
            self.assertEqual([p.name for p in second], ["2026-12-31-blood-2.json", "2026-12-31-blood-2.md"])
            data = json.loads(first[0].read_text())
            self.assertEqual(list(data)[0], "run")
            self.assertEqual(data["run"], run)

    def test_collect_nothing_when_harness_wrote_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(bench.collect(bench.BY_NAME["native"], Path(tmp), Path(tmp, "d"), "x", {}), [])


class ChartTest(unittest.TestCase):
    def test_chart_data_merges_quality_and_speed(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, s = Path(tmp, "q.json"), Path(tmp, "s.json")
            q.write_text(json.dumps({"summary": [
                {"format": "pdf", "docs": 1, "markkit_score": 0.8, "anydoc_score": 0.6, "blood_score": None},
                {"format": "pdf", "docs": 3, "markkit_score": 0.4, "anydoc_score": 0.6, "blood_score": 0.5}]}))
            s.write_text(json.dumps({"rows": [
                {"format": "pdf", "us": {"markkit_o3": 10, "anydoc": 100, "blood": 1}},
                {"format": "pdf", "us": {"markkit_o3": 1000, "anydoc": 100}}]}))
            data = bench.chart_data(q, s)
            [(fmt, slot)] = data["formats"]
            self.assertEqual(fmt, "pdf")
            self.assertAlmostEqual(slot["q"]["markkit"], 0.5)
            self.assertAlmostEqual(slot["q"]["blood"], 0.5)
            self.assertAlmostEqual(slot["us"]["markkit"], 100)
            svg = bench.render_svg(data, "q.json", "s.json")
            self.assertTrue(svg.startswith("<svg"))
            self.assertIn("PDF", svg)

    def test_svg_escapes_names(self):
        data = {"formats": [("<x>", {"q": {"markkit": 0.9}, "us": {}})], "quality_meta": {}, "speed_meta": {}}
        svg = bench.render_svg(data, "<q>", "s")
        self.assertNotIn("<x>", svg)
        self.assertNotIn("<q>", svg)


if __name__ == "__main__":
    unittest.main()
