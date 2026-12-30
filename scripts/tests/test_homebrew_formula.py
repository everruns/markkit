"""Homebrew formula rendering and the CLI binaries workflow contract."""

import importlib.util
import pathlib
import tempfile
import tomllib
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "homebrew_formula", REPO / "scripts" / "homebrew_formula.py"
)
hf = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hf)

SHA = "ab" * 32


def write_sums(d: pathlib.Path, sha: str = SHA) -> None:
    for t in hf.TARGETS:
        (d / f"markkit-{t}.tar.gz.sha256").write_text(f"{sha}  markkit-{t}.tar.gz\n")


class RenderTests(unittest.TestCase):
    def render(self, tag="v1.2.3", repo="everruns/markkit", sha=SHA):
        with tempfile.TemporaryDirectory() as tmp:
            write_sums(pathlib.Path(tmp), sha)
            return hf.render(tag, repo, pathlib.Path(tmp))

    def test_formula_installs_mk_and_markkit(self):
        rb = self.render()
        self.assertIn("class Markkit < Formula", rb)
        self.assertIn('bin.install "mk", "markkit"', rb)
        self.assertIn('conflicts_with "mk"', rb)
        self.assertIn('license "MIT"', rb)
        self.assertIn("#{bin}/mk --version", rb)
        self.assertIn("#{bin}/markkit --version", rb)
        for t in hf.TARGETS:
            self.assertIn(
                f"https://github.com/everruns/markkit/releases/download/v1.2.3/markkit-{t}.tar.gz",
                rb,
            )
        self.assertEqual(rb.count(f'sha256 "{SHA}"'), 3)
        self.assertNotIn("{", rb.replace("#{bin}", ""))

    def test_rejects_bad_tag(self):
        for tag in ["1.2.3", "v1.2", 'v1.2.3"; system "x', "v1.2.3\n"]:
            with self.assertRaises(ValueError, msg=tag):
                self.render(tag=tag)

    def test_rejects_bad_repo(self):
        for repo in ["everruns", 'a/b"; x', "a/b/c"]:
            with self.assertRaises(ValueError, msg=repo):
                self.render(repo=repo)

    def test_rejects_bad_checksum(self):
        for sha in ["", "zz" * 32, "ab" * 31, 'ab" ; system "x']:
            with self.assertRaises(ValueError, msg=sha):
                self.render(sha=sha)

    def test_rejects_missing_checksum_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            write_sums(pathlib.Path(tmp))
            (pathlib.Path(tmp) / "markkit-x86_64-apple-darwin.tar.gz.sha256").unlink()
            with self.assertRaises(ValueError):
                hf.render("v1.2.3", "everruns/markkit", pathlib.Path(tmp))


class WorkflowContractTests(unittest.TestCase):
    wf = (REPO / ".github/workflows/cli-binaries.yml").read_text()

    def test_cli_ships_both_binaries(self):
        cargo = tomllib.loads((REPO / "crates/markkit-cli/Cargo.toml").read_text())
        self.assertEqual({b["name"] for b in cargo["bin"]}, {"mk", "markkit"})
        self.assertIn("mk markkit LICENSE NOTICE", self.wf)

    def test_release_dispatches_cli_binaries(self):
        release = (REPO / ".github/workflows/release.yml").read_text()
        self.assertIn('gh workflow run cli-binaries.yml --ref "$TAG" -f "tag=$TAG"', release)

    def test_tap_token_is_environment_scoped_and_askpass_only(self):
        self.assertIn("environment: homebrew-tap", self.wf)
        self.assertEqual(self.wf.count("secrets.HOMEBREW_TAP_GITHUB_TOKEN"), 1)
        self.assertIn("GIT_ASKPASS", self.wf)
        self.assertNotIn("x-access-token:", self.wf)
        self.assertNotIn("@github.com", self.wf)


if __name__ == "__main__":
    unittest.main()
