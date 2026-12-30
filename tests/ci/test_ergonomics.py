"""scripts/ci/check_ergonomics.py: a sample of ordinary work leaves the corpus only with a reason."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_ergonomics.py"
DIR = "contracts/ergonomics"
EVERYDAY, WIPES, RETIRED = f"{DIR}/everyday.txt", f"{DIR}/wipes.txt", f"{DIR}/retired.txt"
CODE = f"{DIR}/text/form.ts"
KIT_TEST = "crates/kit/tests/ergonomics.rs"
START: dict[str, str | None] = {
    EVERYDAY: "git push\ncat a | head\n",
    WIPES: "rm -rf /\nrm -rf ~\n",
    CODE: "const a = {\n\tmax_token:\t4096,\n};\n",
    RETIRED: "# Removed\n",
    KIT_TEST: f'const DIR: &str = "../../{DIR}";\n',
    "apps/psyche-core/tests/ergonomics.rs": f'const DIR: &str = "../../{DIR}";\n',
}


def _git(repo: Path, *args: str) -> None:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    subprocess.run(["git", *args], cwd=repo, env=env, check=True, capture_output=True, stdin=subprocess.DEVNULL, timeout=60)


def _commit(repo: Path, files: dict[str, str | None]) -> None:
    for rel, text in files.items():
        path = repo / rel
        if text is None:
            path.unlink()
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "--allow-empty", "-m", "step")


def _run(repo: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    args = [sys.executable, str(SCRIPT), "--repo", str(repo), *extra]
    return subprocess.run(args, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60, check=False)


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    """One commit without samples, then one that adds them."""
    _git(tmp_path, "init", "-q", "-b", "main")
    _git(tmp_path, "config", "user.email", "t@example.com")
    _git(tmp_path, "config", "user.name", "t")
    _commit(tmp_path, {"README.md": "x\n"})
    _commit(tmp_path, START)
    return tmp_path


def test_the_repository_passes():
    done = _run(REPO)
    assert done.returncode == 0, done.stdout + done.stderr


def test_the_first_samples_and_later_additions_pass(repo: Path):
    assert _run(repo, "--base", "HEAD^1").returncode == 0
    _commit(repo, {
        EVERYDAY: "cat a | head\nmktemp\ngit push\n",
        CODE: "const a = {\n    max_token:\t4096,\n    pageToken: 1,\n};\n",
        f"{DIR}/text/new.css": ".sk-circle {}\n",
    })
    done = _run(repo, "--base", "HEAD^1")
    assert done.returncode == 0, done.stdout + done.stderr


@pytest.mark.parametrize(
    ("change", "finding"),
    [
        ({EVERYDAY: "git push\n"}, "everyday.txt lost a sample: 'cat a | head'"),
        # A wipe does not become everyday work by moving.
        ({WIPES: "rm -rf /\n", EVERYDAY: "git push\ncat a | head\nrm -rf ~\n"}, "wipes.txt lost a sample: 'rm -rf ~'"),
        ({CODE: "const a = {\n\tmax_token:\t1,\n};\n"}, "form.ts lost a sample: 'max_token:\\t4096,'"),
        ({CODE: None, f"{DIR}/text/b.ts": "b\n"}, "form.ts lost a sample"),
        ({CODE: None}, "text/ holds no sample"),
        ({EVERYDAY: ""}, "everyday.txt is missing or empty"),
        ({WIPES: None}, "wipes.txt is missing or empty"),
        ({EVERYDAY: "git push\n", RETIRED: "everyday.txt\tcat a | head\n"}, "write the file, the line and the reason"),
        ({EVERYDAY: "git push\n", RETIRED: "everyday.txt\tcat a | head\t\n"}, "everyday.txt lost a sample"),
        ({RETIRED: "everyday.txt\tgit push\tToo common.\n"}, "still has what retired.txt lists: git push"),
        ({RETIRED: "text/form.ts\t*\tOld.\n"}, "still has what retired.txt lists: *"),
        ({KIT_TEST: None}, "crates/kit/tests/ergonomics.rs no longer tests"),
        ({KIT_TEST: "\n"}, "crates/kit/tests/ergonomics.rs no longer tests"),
    ],
)
def test_a_weaker_corpus_fails(repo: Path, change: dict[str, str | None], finding: str):
    _commit(repo, change)
    done = _run(repo, "--base", "HEAD^1")
    assert done.returncode == 1, done.stdout + done.stderr
    assert finding in done.stdout


def test_a_reason_retires_one_line_or_a_whole_file(repo: Path):
    _commit(repo, {CODE: "const a = {\n};\n", RETIRED: "text/form.ts\tmax_token:\t4096,\tRenamed by the provider.\n"})
    assert _run(repo, "--base", "HEAD^1").returncode == 0
    _commit(repo, {
        EVERYDAY: "git push\n",
        CODE: None,
        f"{DIR}/text/form.tsx": "x\n",
        RETIRED: "everyday.txt\tcat a | head\tThe tool is gone.\ntext/form.ts\t*\tRenamed to form.tsx.\n",
    })
    done = _run(repo, "--base", "HEAD^1")
    assert done.returncode == 0, done.stdout + done.stderr
    assert "2 retired" in done.stdout


def test_an_unread_base_is_an_error_and_never_a_pass(repo: Path):
    assert _run(repo, "--base", "nowhere").returncode == 2


def test_ci_compares_with_the_base():
    workflow = (REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert "run: python3 scripts/ci/check_ergonomics.py --base HEAD^1\n" in workflow
