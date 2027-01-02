#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Fail when production SQL outside crates/storage/ creates or alters a table.

Mnemosyne (crates/storage/) owns every PostgreSQL table and migration in Psyche.
Only the explicit local SQLite exceptions in ALLOWED may carry table DDL outside
crates/storage/.

The scan is lexical: string literals of Rust files (excluding #[cfg(test)] items,
tests.rs files, and tests/ or examples/ folders) and whole .sql files, with SQL
comments stripped.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

from domain_rust import lex, test_items

# Local SQLite stores outside crates/storage/ that legitimately own their own tables.
ALLOWED: dict[str, str] = {
    "crates/fleet/src/spool.rs": "local SQLite spool for a worker node",
    "crates/fleet/src/sqlite.rs": "local SQLite hub ledger when no PostgreSQL server is used",
    "crates/mind-cli/src/ledger.rs": "local SQLite ledger of the standalone mind CLI",
}

STORAGE_PREFIX = "crates/storage/"
# Quoted SQL strings come first so `--` or `/*` inside literals does not start a comment.
SQL_COMMENT = re.compile(r"('(?:[^']|'')*'|\"(?:[^\"]|\"\")*\")|--[^\n]*|/\*.*?\*/", re.DOTALL)
TABLE_DDL = re.compile(
    r"\b(?:create\s+(?:(?:global|local)\s+)?(?:temp(?:orary)?\s+|unlogged\s+)?table|alter\s+table)\b",
    re.IGNORECASE,
)


def uncommented(text: str) -> str:
    return SQL_COMMENT.sub(lambda match: match[1] or " ", text)


def _production_texts(path: Path) -> list[tuple[int, str]]:
    source = path.read_text(encoding="utf-8")
    if path.suffix == ".sql":
        return [(0, source)]
    code, literals = lex(source)
    tests = test_items(code)
    return [(offset, text) for offset, text in literals if not any(a <= offset < b for a, b in tests)]


def _ddl_hits(path: Path) -> list[tuple[int, str]]:
    source = path.read_text(encoding="utf-8")
    hits: list[tuple[int, str]] = []
    for offset, text in _production_texts(path):
        clean = uncommented(text)
        for match in TABLE_DDL.finditer(clean):
            line = source.count("\n", 0, offset) + 1
            hits.append((line, re.sub(r"\s+", " ", match.group(0)).upper()))
    return hits


def sources(repo: Path) -> list[Path]:
    found: list[Path] = []
    for root in ("crates", "apps"):
        base = repo / root
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*")):
            if not path.is_file():
                continue
            rel = path.relative_to(repo)
            if rel.as_posix().startswith(STORAGE_PREFIX):
                continue
            if path.suffix not in {".rs", ".sql"}:
                continue
            if path.name == "tests.rs" or {"tests", "examples", "target"} & set(rel.parts):
                continue
            found.append(path)
    return found


def problems(repo: Path, allowed: dict[str, str] = ALLOWED) -> list[str]:
    found: list[str] = []
    seen_allowed: set[str] = set()
    for path in sources(repo):
        rel = path.relative_to(repo).as_posix()
        hits = _ddl_hits(path)
        if not hits:
            continue
        if rel in allowed:
            seen_allowed.add(rel)
            continue
        first_line, stmt = hits[0]
        found.append(
            f"{rel}:{first_line}: {stmt} outside {STORAGE_PREFIX}. "
            f"Move table DDL into crates/storage/migrations/, or add an explicit SQLite exception to "
            f"ALLOWED in scripts/ci/check_table_ddl.py"
        )
    for rel in sorted(allowed.keys() - seen_allowed):
        found.append(
            f"{rel}: listed in ALLOWED of scripts/ci/check_table_ddl.py, "
            f"but no table DDL remains there. Remove the stale entry"
        )
    return found


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args(argv)
    found = problems(args.repo.resolve())
    for problem in found:
        print(f"::error::{problem}", file=sys.stderr)
    if found:
        return 1
    print(f"check_table_ddl: no unexpected table DDL outside {STORAGE_PREFIX} ({len(ALLOWED)} allowlisted)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
