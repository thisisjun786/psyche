#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Fail when SQL of one engine names the projection schema of another.

Atropos, Lachesis and Clotho each rebuild one PostgreSQL schema from the ledger.
A query across two of them would tie their rebuilds and their withdrawals
together, so engines pass results through the ledger or a typed contract.

- A file that belongs to an engine may name only the schema of that engine.
- The ledger's own migrations may name none, because they outlive every view.
- In shared code, no single SQL text may name two.
- Only the collection for training and its recovery may name `psyche_corpus`, so
  nothing that runs an agent reads what was collected.
- `PROJECTIONS` in crates/storage/src/schema.rs and SCHEMAS below have to agree.

The scan is lexical: string literals of Rust files and whole SQL files, without
comments. Tests and examples may read any schema. A name put together at run
time is not seen.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

from domain_rust import lex, test_items

# Atropos keeps the old name in the migrations that ran before its rename.
SCHEMAS = {
    "psyche_atropos": "atropos",
    "psyche_recall": "atropos",
    "psyche_lachesis": "lachesis",
    "psyche_clotho": "clotho",
}
# The first matching prefix decides. `None` may name no projection at all.
OWNERS: tuple[tuple[str, str | None], ...] = (
    ("crates/storage/migrations/recall/", "atropos"),
    ("crates/storage/migrations/lachesis/", "lachesis"),
    ("crates/storage/migrations/clotho/", "clotho"),
    ("crates/storage/migrations/", None),
    ("crates/recall-pg/", "atropos"),
    ("crates/cognition/", "atropos"),
    ("crates/embed/", None),
    ("crates/mind-cli/", "atropos"),
    ("apps/psyche-core/src/hygiene", "atropos"),
    ("apps/psyche-core/src/memory", "atropos"),
    ("apps/psyche-core/src/recall", "atropos"),
    ("crates/behavior/", "lachesis"),
    ("apps/psyche-core/src/pieria", "lachesis"),
    ("crates/world/", "clotho"),
    ("apps/psyche-core/src/clotho", "clotho"),
)
# What is collected for training. Whoever runs an agent reaches it through a port.
# `PSYCHE_CORPUS` alone is the setting, and with a dot after it SQL again.
CORPUS = re.compile(r'\bpsyche_corpus\b|\b(?i:psyche_corpus)"?\s*\.')
CORPUS_HOMES = (
    "crates/corpus-pg/",
    "crates/storage/migrations/corpus/",
    "crates/storage/src/schema.rs",
    "crates/storage/src/recovery/",
)
REGISTRY = "crates/storage/src/schema.rs"
NAME = re.compile(r"\b(?:" + "|".join(SCHEMAS) + r")\b", re.IGNORECASE)
REGISTERED = re.compile(r'engine:\s*"(\w+)",\s*schema:\s*"(\w+)"')
# Quoted text goes first, so that `--` inside it starts no comment.
SQL_COMMENT = re.compile(r"('(?:[^']|'')*'|\"(?:[^\"]|\"\")*\")|--[^\n]*|/\*.*?\*/", re.DOTALL)


def uncommented(text: str) -> str:
    return SQL_COMMENT.sub(lambda match: match[1] or " ", text)


def named(text: str) -> set[str]:
    return {name.lower() for name in NAME.findall(uncommented(text))}


def texts(path: Path) -> list[str]:
    source = path.read_text(encoding="utf-8")
    if path.suffix == ".sql":
        return [source]
    code, literals = lex(source)
    tests = test_items(code)
    return [text for offset, text in literals if not any(a <= offset < b for a, b in tests)]


def sources(repo: Path) -> list[Path]:
    found = []
    for root in ("crates", "apps"):
        for path in sorted((repo / root).rglob("*")):
            parts = path.relative_to(repo).parts
            if path.suffix in {".rs", ".sql"} and not {"tests", "examples", "target"} & set(parts):
                found.append(path)
    return found


def problems(repo: Path) -> list[str]:
    found = []
    for path in sources(repo):
        rel = path.relative_to(repo).as_posix()
        owned = next((owner for prefix, owner in OWNERS if rel.startswith(prefix)), "shared")
        for text in texts(path):
            if not rel.startswith(CORPUS_HOMES) and CORPUS.search(uncommented(text)):
                found.append(f"{rel}: psyche_corpus is for training and no agent reads it")
            names = named(text)
            if owned == "shared":
                if len({SCHEMAS[name] for name in names}) > 1:
                    found.append(f"{rel}: one text names {', '.join(sorted(names))}")
                continue
            for name in sorted(names):
                if SCHEMAS[name] != owned:
                    found.append(f"{rel}: {owned or 'the ledger'} names {name}")
    registry = repo / REGISTRY
    registered = REGISTERED.findall(registry.read_text(encoding="utf-8")) if registry.exists() else []
    current = {(engine, schema) for schema, engine in SCHEMAS.items() if schema != "psyche_recall"}
    if set(registered) != current:
        found.append(f"{REGISTRY}: PROJECTIONS and SCHEMAS in this check differ")
    return sorted(set(found))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    found = problems(parser.parse_args().repo)
    for problem in found:
        print(problem, file=sys.stderr)
    if found:
        print("Pass the result through the ledger or a typed contract instead.", file=sys.stderr)
        return 1
    print("Every projection schema is read by its own engine.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
