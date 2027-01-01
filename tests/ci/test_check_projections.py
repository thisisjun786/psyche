"""scripts/ci/check_projections.py on small temporary trees."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_projections.py"
REGISTRY = "crates/storage/src/schema.rs"


def run(repo: Path, files: dict[str, str]) -> tuple[int, str]:
    for rel, text in {REGISTRY: (REPO / REGISTRY).read_text(encoding="utf-8"), **files}.items():
        (repo / rel).parent.mkdir(parents=True, exist_ok=True)
        (repo / rel).write_text(text, encoding="utf-8")
    proc = subprocess.run([sys.executable, str(SCRIPT), "--repo", str(repo)], capture_output=True, text=True, check=False)
    return proc.returncode, proc.stdout + proc.stderr


@pytest.mark.parametrize(
    ("path", "text"),
    [
        ("crates/recall-pg/src/a.sql", "SELECT 1 FROM psyche_lachesis.entries"),
        ("crates/recall-pg/src/a.sql", 'SELECT \'--\', 1 FROM "PSYCHE_CLOTHO".entries'),
        ("crates/cognition/src/a.rs", 'const Q: &str = "SELECT 1 FROM psyche_clotho.entries";'),
        ("apps/psyche-core/src/recall.rs", 'const Q: &str = "SELECT value FROM psyche_clotho.entries";'),
        ("apps/psyche-core/src/hygiene.rs", 'const Q: &str = "SELECT value FROM psyche_clotho.entries";'),
        ("crates/behavior/src/a.rs", 'const Q: &str = r#"SELECT 1 FROM psyche_recall.docs"#;'),
        ("crates/world/src/a.rs", 'const Q: &str = "SELECT 1 FROM psyche_atropos.docs";'),
        ("apps/psyche-core/src/clotho/a.rs", 'const Q: &str = "SELECT 1 FROM psyche_lachesis.entries";'),
        ("crates/storage/migrations/clotho/002.sql", "CREATE VIEW v AS SELECT 1 FROM psyche_atropos.docs"),
        ("crates/storage/migrations/seat/008.sql", "SELECT 1 FROM psyche_atropos.docs"),
        ("apps/psyche-core/src/live.rs", 'const Q: &str = "SELECT 1 FROM psyche_atropos.docs, psyche_clotho.entries";'),
        ("apps/psyche-core/src/live.rs", 'const Q: &str = "SELECT body FROM psyche_corpus.steps";'),
        ("crates/corpus/src/a.rs", 'const Q: &str = "SELECT body FROM psyche_corpus.steps";'),
        ("crates/seat-pg/src/a.sql", 'SELECT 1 FROM "PSYCHE_CORPUS".steps'),
        ("crates/kit/src/a.sql", "SELECT 1 FROM psyche_atropos.docs, psyche_clotho.entries"),
    ],
)
def test_a_crossing_fails(tmp_path: Path, path: str, text: str) -> None:
    code, out = run(tmp_path, {path: text})
    assert code == 1
    assert path in out


def test_own_schema_comments_and_tests_pass(tmp_path: Path) -> None:
    code, out = run(tmp_path, {
        "crates/recall-pg/src/a.sql": "-- not psyche_clotho\n/* nor psyche_lachesis */ SELECT 1 FROM psyche_atropos.docs",
        "crates/storage/migrations/recall/013.sql": "ALTER SCHEMA psyche_recall RENAME TO psyche_atropos",
        "apps/psyche-core/src/corpus.rs": 'const SETTING: &str = "PSYCHE_CORPUS";',
        "crates/corpus-pg/src/a.rs": 'const Q: &str = "SELECT body FROM psyche_corpus.steps";',
        "crates/storage/src/recovery/a.rs": 'const Q: &str = "SELECT body FROM psyche_corpus.steps";',
        "crates/behavior/src/a.rs": '// psyche_atropos\n#[cfg(test)]\nmod tests {\n const Q: &str = "psyche_atropos.docs";\n}\n',
        "crates/recall-pg/tests/a.rs": 'const Q: &str = "psyche_lachesis.entries";',
        "apps/psyche-core/src/live.rs": 'const A: &str = "psyche_atropos.docs"; const B: &str = "psyche_clotho.entries";',
    })
    assert code == 0, out


def test_an_unknown_registration_fails(tmp_path: Path) -> None:
    text = (REPO / REGISTRY).read_text(encoding="utf-8").replace('schema: "psyche_clotho"', 'schema: "psyche_new"')
    code, out = run(tmp_path, {REGISTRY: text})
    assert code == 1
    assert "PROJECTIONS" in out


def test_this_repository_passes() -> None:
    proc = subprocess.run([sys.executable, str(SCRIPT)], capture_output=True, text=True, check=False)
    assert proc.returncode == 0, proc.stderr
