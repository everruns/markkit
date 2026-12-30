#!/usr/bin/env python3
"""Render the everruns/homebrew-tap `markkit` formula for a release tag.

Used by .github/workflows/cli-binaries.yml after the release archives and their
`.sha256` files are uploaded.

Decisions:
- Formula `markkit`, installs `mk` (primary) and `markkit` (same program).
- `conflicts_with "mk"`: homebrew-core's unrelated `mk` also installs bin/mk.
- url/sha256 sit in on_arm/on_intel blocks: current `brew audit`
  (FormulaAudit/ComponentsOrder) rejects them directly inside on_linux.
- Inputs are validated (tag shape, repo shape, 64-hex checksums) so a malformed
  release cannot inject Ruby into a formula users execute.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu")
TAG_RE = re.compile(r"^v\d+\.\d+\.\d+$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")

TEMPLATE = """\
# typed: false
# frozen_string_literal: true

class Markkit < Formula
  desc "Convert documents and web pages to clean Markdown for LLMs"
  homepage "https://github.com/{repo}"
  license "MIT"

  on_macos do
    on_arm do
      url "{base}/markkit-aarch64-apple-darwin.tar.gz"
      sha256 "{aarch64-apple-darwin}"
    end
    on_intel do
      url "{base}/markkit-x86_64-apple-darwin.tar.gz"
      sha256 "{x86_64-apple-darwin}"
    end
  end

  on_linux do
    depends_on arch: :x86_64
    on_intel do
      url "{base}/markkit-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{x86_64-unknown-linux-gnu}"
    end
  end

  conflicts_with "mk", because: "both install an `mk` binary"

  def install
    bin.install "mk", "markkit"
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/mk --version")
    assert_match version.to_s, shell_output("#{{bin}}/markkit --version")
    assert_equal "# Hi", pipe_output("#{{bin}}/mk extract -", "<h1>Hi</h1>").strip
  end
end
"""


def read_sha(sums: Path, target: str) -> str:
    path = sums / f"markkit-{target}.tar.gz.sha256"
    if not path.is_file():
        raise ValueError(f"missing checksum file {path}")
    fields = path.read_text(encoding="utf-8").split()
    sha = fields[0].lower() if fields else ""
    if not SHA_RE.fullmatch(sha):
        raise ValueError(f"invalid sha256 in {path}")
    return sha


def render(tag: str, repo: str, sums: Path) -> str:
    if not TAG_RE.fullmatch(tag):
        raise ValueError(f"invalid tag {tag!r}")
    if not REPO_RE.fullmatch(repo):
        raise ValueError(f"invalid repo {repo!r}")
    values = {t: read_sha(sums, t) for t in TARGETS}
    values["repo"] = repo
    values["base"] = f"https://github.com/{repo}/releases/download/{tag}"
    return TEMPLATE.format(**values)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--sums", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        sys.stdout.write(render(args.tag, args.repo, args.sums))
    except ValueError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
