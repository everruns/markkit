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
            self.assertRegex(name, r"^[a-z][a-z0-9_]*$")  # suite name == mira eval name

    def test_mira_suites_name_a_study_eval_and_headline(self):
        for s in bench.SUITES:
            if s.mira:
                study, _, eval_name = s.mira.partition(":")
                self.assertIn(study, {"python", "rust"}, s.name)
                self.assertTrue(eval_name and s.headline, s.name)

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
        s = bench.BY_NAME["agentdocbench"]
        self.assertEqual(bench.result_stem(s, "2026-12-31", "blood", "vm"), "2026-12-31-blood")

    def test_labels_are_sanitized(self):
        s = bench.BY_NAME["agentdocbench"]
        self.assertEqual(bench.result_stem(s, "2026-12-31", "../../etc/x y", "vm"), "2026-12-31-etc-x-y")

    def test_label_from_flags(self):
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


class MiraTest(unittest.TestCase):
    REPORT = {"cases": [
        {"eval": "agentdocbench", "target": "markkit", "sample": "a", "params": {},
         "scores": [{"scorer": "document_score", "value": 0.8}],
         "transcript": {"final_response": "# md", "metadata": {"format": "pdf", "corpus": "native"},
                        "metrics": {"time_ms": 10.0}}},
        {"eval": "agentdocbench", "target": "anydoc", "sample": "a", "params": {},
         "scores": [{"scorer": "document_score", "value": 0.0}],
         "transcript": {"error": "boom", "metadata": {"format": "pdf", "corpus": "native"}, "metrics": {}}},
        {"eval": "agentdocbench", "target": "anydoc", "sample": "b.doc", "params": {},
         "scores": [{"scorer": "document_score", "value": 0, "na": True}],
         "transcript": {"metadata": {"format": "html", "corpus": "native"}}},
        {"eval": "agentdocbench", "target": "markkit", "sample": "b.doc", "params": {},
         "scores": [{"scorer": "document_score", "value": 1.0}],
         "transcript": {"metadata": {"format": "doc", "corpus": "legacy"}, "metrics": {"time_ms": 2.0}}},
    ]}

    def test_summary_groups_by_format_and_target(self):
        suite = bench.BY_NAME["agentdocbench"]
        rows = {(r["group"], r["target"]): r for r in bench.mira_summary(suite, self.REPORT)}
        self.assertAlmostEqual(rows[("pdf", "markkit")]["score"], 0.8)
        self.assertEqual(rows[("pdf", "markkit")]["time_ms"], 10.0)
        self.assertEqual(rows[("pdf", "anydoc")]["failed"], 1)
        self.assertEqual(rows[("pdf", "anydoc")]["score"], 0.0)
        self.assertIsNone(rows[("html", "anydoc")]["score"])  # N/A stays out of means
        self.assertIn(("doc (legacy)", "markkit"), rows)

    def test_markdown_lists_failures(self):
        md = bench.mira_markdown(bench.BY_NAME["agentdocbench"], self.REPORT)
        self.assertIn("| pdf | 0.000 (1 failed) | 0.800 |", md)
        self.assertIn("anydoc on a (pdf): boom", md)

    def test_collect_drops_markdown_output_and_adds_run(self):
        suite = bench.BY_NAME["agentdocbench"]
        with tempfile.TemporaryDirectory() as tmp:
            scratch, dest = Path(tmp, "s"), Path(tmp, "d")
            scratch.mkdir()
            (scratch / "report.json").write_text(json.dumps(self.REPORT))
            json_path, md_path = bench.collect_mira(suite, scratch, dest, "2027-01-01", {"suite": "agentdocbench"})
            data = json.loads(json_path.read_text())
            self.assertEqual(list(data)[0], "run")
            self.assertNotIn("final_response", data["cases"][0]["transcript"])
            self.assertEqual(data["cases"][0]["transcript"]["final_response_chars"], 4)
            self.assertTrue(md_path.read_text().startswith("# agentdocbench"))

    def test_engine_options_split_our_flags(self):
        with tempfile.TemporaryDirectory() as tmp:
            Path(tmp, "cli.mjs").write_text("")
            rest, env, label = bench.engine_options(["--anydoc", "--blood", tmp, "--legacy", "--samples", "x"])
        self.assertEqual(rest, ["--samples", "x"])
        self.assertEqual(label, ["anydoc", "blood", "legacy"])
        self.assertEqual(env["BLOOD_DIR"], str(Path(tmp).resolve()))

    def test_blood_needs_checkout(self):
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(SystemExit):
            bench.engine_options(["--blood", tmp])

    def test_chart_reads_mira_report(self):
        q = bench.quality_by_format(self.REPORT)
        self.assertEqual(q["pdf"], {"markkit": 0.8, "anydoc": 0.0})
        self.assertEqual(q["doc"], {"markkit": 1.0})


class SpeedTest(unittest.TestCase):
    REPORT = {"cases": [
        {"eval": "wasm_speed", "target": t, "sample": s, "params": {},
         "scores": [{"scorer": "succeeded", "value": 1.0}],
         "transcript": {"metadata": {"format": f, "category": f}, "error": err,
                        "metrics": {} if err else {"time_ms": ms, "input_bytes": 2048.0}}}
        for t, s, f, ms, err in (("markkit_o3", "docx/a.docx", "docx", 0.04, None),
                                 ("blood", "docx/a.docx", "docx", 0.01, None),
                                 ("markkit_o3", "pdf/scan.pdf", "pdf", 0, "empty output"),
                                 ("blood", "pdf/scan.pdf", "pdf", 0.02, None))]}

    def test_speed_markdown_is_per_case_with_ratio_and_failures(self):
        md = bench.mira_markdown(bench.BY_NAME["wasm_speed"], self.REPORT)
        self.assertIn("| docx/a.docx | docx | 40.0 µs | 10.0 µs | 4.00x | 2.0 KiB |", md)
        self.assertIn("| pdf/scan.pdf | pdf | - | 20.0 µs | - |", md)
        self.assertIn("markkit_o3 on pdf/scan.pdf: empty output", md)

    def test_chart_reads_mira_speed_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, s = Path(tmp, "q.json"), Path(tmp, "s.json")
            q.write_text(json.dumps(MiraTest.REPORT))
            s.write_text(json.dumps(self.REPORT))
            data = dict(bench.chart_data(q, s)["formats"])
            self.assertAlmostEqual(data["docx"]["us"]["markkit"], 40.0)
            self.assertAlmostEqual(data["docx"]["us"]["blood"], 10.0)
            self.assertNotIn("markkit", data["pdf"]["us"])  # failed cases are not timed


class CollectTest(unittest.TestCase):
    def test_collect_adds_run_block_and_avoids_overwrite(self):
        suite = bench.BY_NAME["ocr"]
        with tempfile.TemporaryDirectory() as tmp:
            scratch, dest = Path(tmp, "s"), Path(tmp, "d")
            scratch.mkdir()
            (scratch / "summary.json").write_text(json.dumps({"results": [], "run": "old"}))
            run = {"suite": "ocr"}
            first = bench.collect(suite, scratch, dest, "2026-12-31-vm", run)
            second = bench.collect(suite, scratch, dest, "2026-12-31-vm", run)
            self.assertEqual([p.name for p in first], ["2026-12-31-vm.json"])
            self.assertEqual([p.name for p in second], ["2026-12-31-vm-2.json"])
            data = json.loads(first[0].read_text())
            self.assertEqual(list(data)[0], "run")
            self.assertEqual(data["run"], run)

    def test_collect_nothing_when_harness_wrote_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(bench.collect(bench.BY_NAME["ocr"], Path(tmp), Path(tmp, "d"), "x", {}), [])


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
