#!/usr/bin/env python3
"""Fail when a change weakens the coding ergonomics samples (contracts/ergonomics/README.md).

    python3 scripts/ci/check_ergonomics.py                  # the samples and their tests are there
    python3 scripts/ci/check_ergonomics.py --base HEAD^1    # and no sample left without a reason

Every line is one sample. A line removed or changed since the base commit needs an entry in retired.txt with
the file, the line and the reason. The two Rust tests prove what the samples promise, so they have to stay.
Like the other checks of a change, it reads commits and not the working tree.
"""

from __future__ import annotations

import argparse
import sys
from dataclasses import dataclass
from pathlib import Path

from check_migration_numbers import GitError, _commit, _git

DIR = "contracts/ergonomics"
RETIRED = "retired.txt"
LISTS = ("everyday.txt", "wipes.txt")
TESTS = ("crates/kit/tests/ergonomics.rs", "apps/psyche-core/tests/ergonomics.rs")
WHOLE_FILE = "*"


@dataclass(frozen=True)
class Corpus:
    """The samples of each file, the retired ones as (file, sample), and the entries that cannot be read."""

    samples: dict[str, frozenset[str]]
    retired: frozenset[tuple[str, str]]
    malformed: tuple[str, ...]


def corpus_at(repo: Path, rev: str) -> Corpus:
    commit = _commit(repo, rev)
    samples: dict[str, frozenset[str]] = {}
    retired: set[tuple[str, str]] = set()
    malformed: list[str] = []
    for path in filter(None, _git(repo, "ls-tree", "-r", "-z", "--name-only", commit, "--", f"{DIR}/").split("\0")):
        name = path.removeprefix(f"{DIR}/")
        if name == "README.md":
            continue
        lines = [line.strip() for line in _git(repo, "show", f"{commit}:{path}").split("\n") if line.strip()]
        if name != RETIRED:
            samples[name] = frozenset(lines)
            continue
        for line in lines:
            if line.startswith("#"):
                continue
            # The sample may hold tabs, so the file and the reason are split off at the ends.
            file, _, rest = line.partition("\t")
            sample, _, reason = rest.rpartition("\t")
            if file and sample.strip() and reason.strip():
                retired.add((file, sample.strip()))
            else:
                malformed.append(line)
    return Corpus(samples, frozenset(retired), tuple(malformed))


def judge(base: Corpus | None, head: Corpus) -> list[str]:
    findings = [f"{DIR}/{name} is missing or empty" for name in LISTS if not head.samples.get(name)]
    if not any(lines for name, lines in head.samples.items() if name.startswith("text/")):
        findings.append(f"{DIR}/text/ holds no sample")
    findings += [f"{DIR}/{RETIRED}: write the file, the line and the reason with tabs between them, not {line!r}" for line in head.malformed]
    for name, sample in sorted(head.retired):
        if name in head.samples and (sample == WHOLE_FILE or sample in head.samples[name]):
            findings.append(f"{DIR}/{name} still has what {RETIRED} lists: {sample}")
    for name, before in sorted(base.samples.items() if base else ()):
        if (name, WHOLE_FILE) in head.retired:
            continue
        for sample in sorted(before - head.samples.get(name, frozenset())):
            if (name, sample) not in head.retired:
                findings.append(f"{DIR}/{name} lost a sample: {sample!r}. Restore it, or give the reason in {DIR}/{RETIRED}")
    return findings


def missing_tests(repo: Path, rev: str) -> list[str]:
    commit = _commit(repo, rev)
    return [f"{path} no longer tests {DIR}" for path in TESTS if DIR not in _git(repo, "show", f"{commit}:{path}", check=False)]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", help="base commit; without it only the head commit is checked")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        head = corpus_at(repo, args.head)
        findings = judge(corpus_at(repo, args.base) if args.base else None, head) + missing_tests(repo, args.head)
    except GitError as exc:
        print(f"check_ergonomics: {exc}", file=sys.stderr)
        return 2
    if findings:
        print("\n".join(f"::error::{finding}" for finding in findings))
        return 1
    count = sum(map(len, head.samples.values()))
    print(f"check_ergonomics: {count} sample line(s) in {len(head.samples)} file(s), {len(head.retired)} retired")
    return 0


if __name__ == "__main__":
    sys.exit(main())
