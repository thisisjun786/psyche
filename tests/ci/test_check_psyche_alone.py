"""scripts/ci/check_psyche_alone.py: a new path into LINA's files fails, and so does an entry nothing needs."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/check_psyche_alone.py"
CROSSINGS = ".github/psyche-crossings.txt"
CODE = "crates/method/a.mjs"
OPENS = 'read("../../apps/client/words.json")\n'


def git(repo: Path, *args: str) -> None:
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env |= {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args], cwd=repo, env=env, check=True,
                   capture_output=True, timeout=60)


def write(repo: Path, files: dict[str, str | None]) -> None:
    for name, text in files.items():
        path = repo / name
        if text is None:
            path.unlink()
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    git(repo, "add", "--all")


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    git(tmp_path, "init", "-q", "-b", "main")
    write(tmp_path, {CROSSINGS: "# Known.\n", CODE: "export {};\n"})
    git(tmp_path, "commit", "-q", "-m", "base")
    return tmp_path


def run(repo: Path, *args: str) -> tuple[int, str]:
    done = subprocess.run([sys.executable, str(SCRIPT), "--root", str(repo), *args], capture_output=True, text=True, check=False, timeout=60)
    return done.returncode, done.stdout + done.stderr


@pytest.mark.parametrize(("text", "path"), [
    (OPENS, "apps/client/words.json"),
    ('include_str!("../../../services/node/src/run.rs")\n', "services/node/src/run.rs"),
    ("// As in services/node/src/drive.rs.\n", "services/node/src/drive.rs"),
    ("See [the installer](../deploy/server/install.sh).\n", "deploy/server/install.sh"),
    ("read(`../../../behavior-engine/prompts/workers/${name}.md`)\n", "behavior-engine/prompts/workers"),
    ("read(`../../../agents/prompts/workers/${name}.md`)\n", "agents/prompts/workers"),
])
def test_a_new_path_into_lina_fails_with_its_line(repo: Path, text: str, path: str):
    write(repo, {CODE: "\n" + text})
    code, out = run(repo)
    assert code == 1
    assert f"{CODE}:2: a path into LINA's files: {path}\n" in out


def test_a_link_into_lina_fails(repo: Path):
    (repo / "crates/method/words.json").symlink_to("../../../lina/apps/client/words.json")
    (repo / "crates/method/near.json").symlink_to("../../apps/client/words.json")
    git(repo, "add", "--all")
    assert "crates/method/near.json:1: a path into LINA's files: apps/client/words.json\n" in run(repo)[1]


@pytest.mark.parametrize("text", [
    'grep("apps/");\n', 'fetch("https://example.invalid/apps/details/x");\n', 'home.join(".agents/prompts");\n',
    "the core/shell boundary\n", 'import "./core/oauth/index.js";\n', "my-core/src/x\n",
])
def test_other_paths_pass(repo: Path, text: str):
    write(repo, {CODE: text})
    assert run(repo) == (0, "check_psyche_alone: 0 known crossing(s) in 0 entries, 0 new, 0 gone\n")


def test_a_known_crossing_passes_until_one_more_joins_it(repo: Path):
    write(repo, {CODE: OPENS, CROSSINGS: f"{CODE} apps/client/words.json\n"})
    assert run(repo)[0] == 0
    write(repo, {CODE: OPENS * 2})
    code, out = run(repo)
    assert code == 1
    assert f"{CODE}:2: a path into LINA's files: apps/client/words.json (1 known, 2 found)\n" in out


def test_an_entry_nothing_needs_fails_until_shrink_drops_it(repo: Path):
    write(repo, {CODE: OPENS, CROSSINGS: f"# Known.\n{CODE} apps/client/words.json 2\n{CODE} services/node/src\n"})
    code, out = run(repo)
    assert code == 1
    assert f"{CROSSINGS}: gone from the code, remove it with --shrink: {CODE} services/node/src\n" in out
    assert run(repo, "--shrink")[0] == 0
    assert (repo / CROSSINGS).read_text(encoding="utf-8") == f"# Known.\n{CODE} apps/client/words.json\n"


def test_shrink_adds_nothing(repo: Path):
    write(repo, {CODE: OPENS})
    assert run(repo, "--shrink")[0] == 1
    assert (repo / CROSSINGS).read_text(encoding="utf-8") == "# Known.\n"


@pytest.mark.parametrize("original", [CODE, "method-engine/a.mjs"])
def test_the_list_gains_nothing_but_moves_with_a_file(repo: Path, original: str):
    if original != CODE:
        write(repo, {CODE: None})
    write(repo, {original: OPENS, CROSSINGS: f"{original} apps/client/words.json\n"})
    git(repo, "commit", "-q", "-m", "known")
    write(repo, {original: None, "crates/method/b.mjs": OPENS, CROSSINGS: "crates/method/b.mjs apps/client/words.json\n"})
    assert run(repo, "--base", "HEAD")[0] == 0
    write(repo, {CODE: OPENS, CROSSINGS: f"{CODE} apps/client/words.json\ncrates/method/b.mjs apps/client/words.json\n"})
    code, out = run(repo, "--base", "HEAD")
    assert code == 1
    assert "the list only shrinks, and this is not in it at HEAD: crates/method/b.mjs apps/client/words.json\n" in out


def test_moving_both_ends_of_a_prompt_crossing_keeps_its_count(repo: Path):
    old = "agents/prompts/workers"
    new = "behavior-engine/prompts/workers"
    write(repo, {CODE: None, "toolbox/a.mjs": old, CROSSINGS: f"toolbox/a.mjs {old}\n"})
    git(repo, "commit", "-q", "-m", "known")
    write(repo, {"toolbox/a.mjs": None, CODE: new, CROSSINGS: f"{CODE} {new}\n"})
    assert run(repo, "--base", "HEAD")[0] == 0
    write(repo, {CODE: f"{new}\n{new}\n", CROSSINGS: f"{CODE} {new} 2\n"})
    code, out = run(repo, "--base", "HEAD")
    assert code == 1 and "the list only shrinks" in out


def test_what_list_prints_is_a_list_that_passes(repo: Path):
    write(repo, {CODE: OPENS * 2 + "// services/node/src/lib.rs\n"})
    write(repo, {CROSSINGS: run(repo, "--list")[1]})
    assert run(repo)[0] == 0


def test_a_path_in_core_counts_only_when_its_file_is_not_here(repo: Path):
    write(repo, {"core/src/memory/recall.rs": "\n", CODE: "// core/src/memory/recall.rs, core/src/memory/ and core/src/goals/run.rs\n", CROSSINGS: ""})
    code, out = run(repo)
    assert code == 1 and f"{CODE}:1: a path into LINA's files: core/src/goals/run.rs" in out
    assert "core/src/memory" not in out
    (repo / "core/src/memory/recall.rs").unlink()
    write(repo, {})
    code, out = run(repo)
    assert code == 1 and "a path into LINA's files: core/src/memory/recall.rs" in out


@pytest.mark.parametrize("path", ["crates/lina/a.rs", "docs/lina-guide.md", "tools/LinaHome.txt"])
def test_a_file_named_for_the_product_fails(repo: Path, path: str):
    write(repo, {path: "text\n"})
    code, out = run(repo)
    assert code == 1 and f"{path}: rename the file" in out


@pytest.mark.parametrize("text", ["Carolina and Selina", "a disciplinary rule", "DISCIPLINARY", "alina", "a linac"])
def test_words_that_only_contain_the_letters_pass(repo: Path, text: str):
    write(repo, {CODE: f"{text}\n"})
    assert run(repo)[0] == 0


@pytest.mark.parametrize(("path", "fixed", "leak"), [
    ("README.md", "Copyright (c) 2026 LINA", "LINA Server"),
    ("crates/storage/tests/upgrade.sh", "CREATE ROLE lina_refiner;", "CREATE ROLE lina_server;"),
    ("docs/store.md", "`lina_app` sets `lina.agent_id`", "the `lina` role"),
])
def test_an_exemption_covers_only_its_fixed_words(repo: Path, path: str, fixed: str, leak: str):
    write(repo, {path: f"{fixed}\n"})
    assert run(repo)[0] == 0
    write(repo, {path: f"{fixed}\n{fixed} {leak}\n"})
    code, out = run(repo)
    assert code == 1 and f"{path}:2: use Psyche" in out and f"{path}:1:" not in out


def test_applied_migrations_and_decisions_keep_the_name(repo: Path):
    write(repo, {"crates/storage/postgres/migrations/0082_lina_agent.sql": "-- LINA\n", "docs/decisions/0006-lina-is-built-on-psyche.md": "LINA\n",
                 "README.md": "[why](docs/decisions/0006-lina-is-built-on-psyche.md)\n"})
    assert run(repo)[0] == 0


def test_the_repository_has_no_known_crossing():
    listed = (SCRIPT.parents[2] / CROSSINGS).read_text(encoding="utf-8").splitlines()
    assert [line for line in listed if line.strip() and not line.startswith("#")] == []
