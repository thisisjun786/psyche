"""Tests for scripts/ci/check_table_ddl.py."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_table_ddl.py"

sys.path.insert(0, str(REPO / "scripts" / "ci"))
import check_table_ddl as mod


def _seed_allowed(repo: Path) -> None:
    for rel in mod.ALLOWED:
        target = repo / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text('const SQL: &str = "CREATE TABLE IF NOT EXISTS ok(id INTEGER)";\n', encoding="utf-8")


def _run(repo: Path, files: dict[str, str], *, seed_allowed: bool = True) -> tuple[int, str]:
    if seed_allowed:
        _seed_allowed(repo)
    for rel, text in files.items():
        target = repo / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
    proc = subprocess.run(
        [sys.executable, str(SCRIPT), "--repo", str(repo)],
        capture_output=True, text=True, check=False,
    )
    return proc.returncode, proc.stdout + proc.stderr


@pytest.mark.parametrize(
    ("path", "text", "expected"),
    [
        ("crates/seat-pg/src/bad.rs", 'const Q: &str = "CREATE TABLE rogue (id int)";\n', "CREATE TABLE"),
        ("crates/recall-pg/src/bad.rs", 'const Q: &str = r#"create temp table scratch (id int)"#;\n', "CREATE TEMP TABLE"),
        ("crates/cognition/src/bad.rs", 'const Q: &str = "CREATE UNLOGGED TABLE fast (id int)";\n', "CREATE UNLOGGED TABLE"),
        ("crates/backend/src/bad.sql", "ALTER TABLE deliveries ADD COLUMN note text;\n", "ALTER TABLE"),
        ("apps/psyche-core/src/release.rs", 'fn live() { let _ = "CREATE TABLE sneak (id int)"; }\n', "CREATE TABLE"),
    ],
)
def test_table_ddl_outside_storage_fails_with_nonzero_exit(
    tmp_path: Path, path: str, text: str, expected: str,
) -> None:
    code, out = _run(tmp_path, {path: text})
    assert code == 1
    assert path in out
    assert expected in out


def test_storage_comments_and_tests_pass(tmp_path: Path) -> None:
    code, out = _run(tmp_path, {
        "crates/storage/migrations/seat/999.sql": "CREATE TABLE psyche_seat.ok (id bigint);\n",
        "crates/storage/src/forge/schema.rs": 'const DDL: &str = "CREATE TABLE IF NOT EXISTS repos (id int)";\n',
        "crates/seat-pg/src/clean.rs": (
            "// CREATE TABLE commented_out (id int);\n"
            'const Q: &str = "-- CREATE TABLE sql_comment (id int)\\n/* ALTER TABLE x ADD y int */ SELECT 1";\n'
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    const T: &str = "CREATE TABLE test_only (id int)";\n'
            "}\n"
        ),
        "crates/seat-pg/src/tests.rs": 'const T: &str = "ALTER TABLE test_file ADD COLUMN x int";\n',
        "crates/seat-pg/tests/integration.rs": 'const T: &str = "CREATE TABLE integ (id int)";\n',
        "crates/seat-pg/examples/demo.rs": 'const T: &str = "CREATE TABLE demo (id int)";\n',
    })
    assert code == 0, out


def test_stale_allowlist_entry_fails(tmp_path: Path) -> None:
    code, out = _run(tmp_path, {}, seed_allowed=False)
    assert code == 1
    assert "stale entry" in out


def test_real_repository_passes() -> None:
    proc = subprocess.run([sys.executable, str(SCRIPT)], capture_output=True, text=True, check=False)
    assert proc.returncode == 0, proc.stdout + proc.stderr
