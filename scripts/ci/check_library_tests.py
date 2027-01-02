"""Every script a skill of an official pack (crates/packs/*/skills) ships has a test, or a line in UNTESTED that says why not.

A script is a code file under a skill's scripts/ folder (a known extension, or no extension and a
shebang) that is not a test, a test helper or a file in a test/ folder. It has a test when a test
(a `*.test.*` file) of its skill names it, or names a file that names it: a quoted relative path
resolves from the naming file, any other quoted string matches by file name. The library CI job
runs those tests (.github/workflows/ci.yml).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKS = ROOT / "crates" / "packs"
CODE = {".mjs", ".js", ".ts", ".sh", ".py", ".lean"}
QUOTED = re.compile(r"""["'`]([^"'`\s]+)["'`]""")
TEST = re.compile(r"\.test\.")
TEST_SUPPORT = re.compile(r"\.test(-helper)?\.")

# Test files executed by the Toolbox job in .github/workflows/ci.yml (regexes on paths relative to crates/packs).
CI_TEST_PATTERNS: tuple[re.Pattern[str], ...] = (
    re.compile(r"^[^/]+/skills/[^/]+/scripts/[^/]+\.test\.mjs$"),
    re.compile(r"^psys-pack-coding/skills/follow-playbook/scripts/watch-pr/[^/]+\.test\.ts$"),
    re.compile(r"^psys-pack-coding/skills/statechart/scripts/test/[^/]+\.test\.ts$"),
)

# Paths relative to crates/packs.
UNTESTED = {
    "psys-pack-coding/skills/follow-playbook/scripts/worktree-audit.sh":
        "reads the live worktrees, pull requests and chat transcripts of the machine it runs on",
    "psys-pack-coding/skills/show-me-your-work/scripts/log.sh":
        "a short shell helper that appends one escaped row; it had no test in v0.0.1-alpha.1",
}


def _is_test_support(path: Path, folder: Path) -> bool:
    return bool(TEST_SUPPORT.search(path.name)) or "test" in path.relative_to(folder).parts[:-1]


def _is_script(path: Path) -> bool:
    if path.suffix in CODE:
        return True
    with path.open("rb") as fh:
        return not path.suffix and fh.read(2) == b"#!"


def _named(path: Path, files: dict[str, list[Path]]) -> set[Path]:
    named: set[Path] = set()
    for literal in QUOTED.findall(path.read_text(encoding="utf-8", errors="replace")):
        if literal.startswith(("./", "../")):
            named.add((path.parent / literal).resolve())
        else:
            named.update(files.get(literal.rsplit("/", 1)[-1], ()))
    return named


def untested(packs: Path = PACKS) -> list[str]:
    """The scripts of the packs that no test reaches, as paths relative to ``packs``."""
    found: list[str] = []
    for folder in sorted(packs.glob("*/skills/*/scripts")):
        every = [p.resolve() for p in folder.rglob("*") if p.is_file() and "node_modules" not in p.parts]
        files: dict[str, list[Path]] = {}
        for p in every:
            files.setdefault(p.name, []).append(p)
        reached: set[Path] = set()
        todo = [p for p in every if TEST.search(p.name)]
        while todo:
            for p in _named(todo.pop(), files) - reached:
                if p.is_file():
                    reached.add(p)
                    todo.append(p)
        found += [str(p.relative_to(packs.resolve())) for p in every
                  if not _is_test_support(p, folder.resolve()) and _is_script(p) and p not in reached]
    return sorted(found)


def unwired_tests(
    packs: Path = PACKS,
    patterns: tuple[re.Pattern[str], ...] = CI_TEST_PATTERNS,
) -> list[str]:
    """Test files under ``packs`` that no step of the CI toolbox job runs."""
    base = packs.resolve()
    found: list[str] = []
    for folder in sorted(packs.glob("*/skills/*/scripts")):
        for p in folder.rglob("*"):
            if not p.is_file() or "node_modules" in p.parts:
                continue
            if not TEST.search(p.name):
                continue
            rel = p.resolve().relative_to(base).as_posix()
            if not any(pattern.fullmatch(rel) for pattern in patterns):
                found.append(rel)
    return sorted(found)


def problems(
    packs: Path = PACKS,
    listed: dict[str, str] = UNTESTED,
    wired: tuple[re.Pattern[str], ...] | None = CI_TEST_PATTERNS,
) -> list[str]:
    missing = untested(packs)
    out = [f"crates/packs/{s}: no test names it. Add a test, or list it with the reason in "
           f"UNTESTED of scripts/ci/check_library_tests.py" for s in missing if s not in listed]
    out += [f"crates/packs/{s}: listed in UNTESTED but it has a test or is gone. Remove the line"
            for s in listed if s not in missing]
    if wired is not None:
        out += [
            f"crates/packs/{t}: test file is not run by CI (.github/workflows/ci.yml). "
            f"Use *.test.mjs directly under scripts/ or wire it into the toolbox job and "
            f"CI_TEST_PATTERNS in scripts/ci/check_library_tests.py"
            for t in unwired_tests(packs, wired)
        ]
    return out


if __name__ == "__main__":
    found = problems()
    print("\n".join(found) or "Every library script has a CI-wired test or a listed reason.")
    sys.exit(1 if found else 0)
