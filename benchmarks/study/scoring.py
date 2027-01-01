"""Exact upstream quality scorers for the public corpora (WCXB, AgentDocBench).

Decision: this file, the vendored scorers and the pinned corpus files form the
corpus/scorer contract (common.contract). Subjects, engines and timing live in
study.py and timing.py, so adding an engine or changing how a run is timed never
invalidates the committed quality baseline.
"""
from html.parser import HTMLParser
import importlib.util
import json
import sys

from common import ROOT, safe_path

sys.path.insert(0, str(ROOT / "vendor"))


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


WCXB = module("wcxb", ROOT / "vendor/wcxb/evaluate.py")
ADB = module("agentdocbench", ROOT / "vendor/agentdocbench/score.py")

WCXB_METRICS = ["f1", "precision", "recall", "with_recall", "boilerplate_exclusion"]
ADB_METRICS = ["document_score", "sentences", "text_f1", "order", "table_cells_f1"]


class VisibleText(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts = []

    def handle_data(self, value):
        self.parts.append(value)

    def handle_starttag(self, tag, attrs):
        if tag == "br":
            self.parts.append("\n")

    def handle_endtag(self, tag):
        if tag in {"p", "div", "li", "td", "th", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre"}:
            self.parts.append("\n")


def plain(markdown):
    from markdown_it import MarkdownIt
    parser = VisibleText()
    parser.feed(MarkdownIt("commonmark").enable("table").render(markdown))
    return "".join(parser.parts)


def values(row, markdown, cache):
    truth = json.loads(safe_path(cache, row["truth"]).read_text())
    if row["suite"] == "wcxb":
        gt = truth["ground_truth"]
        text = plain(markdown)
        # Match upstream load_ground_truth: empty/absent full-text labels remain
        # in the denominator with the empty reference; snippets still apply.
        p, r, f1 = WCXB.word_f1(text, gt.get("main_content", "") or "")
        result = {"precision": p, "recall": r, "f1": f1}
        if gt.get("with"):
            result["with_recall"] = WCXB.snippet_check(text, gt["with"])
        if gt.get("without"):
            result["boilerplate_exclusion"] = 1 - WCXB.snippet_check(text, gt["without"])
        return result
    reference = safe_path(cache, row["reference"]).read_text() if row.get("reference") else ""
    scores = ADB.score(row["id"], markdown, truth=truth, reference=reference)
    result = {"document_score": scores["score"]}
    if "sentences" in scores:
        found, total = scores["sentences"]
        result["sentences"] = found / total
    if "text" in scores:
        result["text_f1"] = scores["text"]["f1"]
    if "order" in scores:
        result["order"] = scores["order"]
    if "tables" in scores:
        result["table_cells_f1"] = scores["tables"]["cell_f1"]
    return result
