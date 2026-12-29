# SPDX-License-Identifier: AGPL-3.0-only
"""The migrations of the original store stay out of everything Psyche ships."""

import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STORE = re.compile(r"postgres/(?:migrations|initdb|renames\.tsv|compose\.yaml)")


def test_no_program_reads_the_original_store() -> None:
    tracked = subprocess.run(
        ["git", "ls-files", "*.rs"], cwd=ROOT, capture_output=True, text=True, check=True,
    ).stdout.splitlines()
    readers = {file for file in tracked if STORE.search((ROOT / file).read_text(encoding="utf-8"))}
    # This test restores the dependency tables of a store that has them.
    assert readers == {"crates/storage/tests/recovery/dependencies.rs"}


def test_the_storage_package_leaves_the_original_store_out() -> None:
    packed = subprocess.run(
        ["cargo", "package", "--list", "--allow-dirty", "--offline", "-p", "psyche-storage"],
        cwd=ROOT, capture_output=True, text=True, check=True,
    ).stdout.splitlines()
    assert "migrations/withdraw.sql" in packed
    assert [file for file in packed if STORE.search(file)] == []
