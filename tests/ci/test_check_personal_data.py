"""A pull request that adds a secret or personal data fails, by its form or by a name from the secret list."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/check_personal_data.py"


def git(*args: str) -> None:
    subprocess.run(["git", *args], check=True, capture_output=True)


@pytest.fixture(autouse=True)
def repository(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    for key in [key for key in os.environ if key.startswith("GIT_")]:
        monkeypatch.delenv(key)
    for key, value in {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_COMMITTER_NAME": "t",
                       "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_EMAIL": "t@example.invalid", "PERSONAL_DATA_NAMES": ""}.items():
        monkeypatch.setenv(key, value)
    monkeypatch.chdir(tmp_path)
    git("init", "-q")
    commit("old.txt", "/home/" + "somebody\n")


def commit(file: str, text: str) -> None:
    Path(file).write_text(text, encoding="utf-8")
    git("add", "--all")
    git("commit", "-q", "-m", file)


def check(*args: str) -> tuple[int, str]:
    run = subprocess.run([sys.executable, str(SCRIPT), *(args or ("--base", "HEAD^1"))], capture_output=True, text=True, check=False)
    return run.returncode, run.stdout + run.stderr


# Each is put together here, so that this file passes the check itself.
@pytest.mark.parametrize(("rule", "text"), [
    ("home-path", "/home/" + "somebody/x"), ("home-path", "/Users/" + "somebody"), ("windows-home-path", "C:\\Users\\" + "somebody"),
    ("machine-hostname", "somebodys-" + "macbook"), ("machine-hostname", "mac-of-x" + ".local"), ("machine-hostname", "box.tail1" + ".ts.net"),
    ("email", "somebody@" + "mail.com"), ("github-profile", "https://github.com/" + "somebody"),
    ("private-key", "-----BEGIN OPENSSH " + "PRIVATE KEY-----"), ("service-token", "ghp_" + "a1B2" * 9), ("service-token", "AKIA" + "ABCD" * 4),
])
def test_an_added_line_with_such_a_form_fails_and_is_not_printed(rule: str, text: str):
    commit("new.txt", f"fine\nsee {text} here\n")
    code, out = check()
    assert code == 1 and f"new.txt:2: {rule}" in out
    assert text not in out


@pytest.mark.parametrize("text", [
    "/home/user/x", "/Users/me", "C:\\Users\\Public", "a@example.com", "git@github.com", "https://github.com/lina-system",
    "https://github.com/some/project", "x86_64-pc-windows-msvc", "mcp-server", "AGENTS.local.md", "before.local",
])
def test_examples_and_program_names_pass(text: str):
    commit("new.txt", f"{text}\n")
    assert check()[0] == 0


@pytest.mark.parametrize("file", [
    "LICENSES/vendor.txt", "pkg/LICENSE.md", "NOTICE", "pkg/NOTICE.txt",
    "agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt", "TEST-DATA-NOTICES.txt",
])
def test_only_email_is_allowed_in_licence_text(file: str):
    Path(file).parent.mkdir(parents=True, exist_ok=True)
    address = "contact@" + "mail.com"
    commit(file, address)
    assert check()[0] == 0
    commit(file, address + " ghp_" + "a1B2" * 9)
    for args in [(), ("--all",)]:
        code, out = check(*args)
        assert code == 1 and f"{file}:1: service-token" in out
        assert f"{file}:1: email" not in out


def test_email_still_fails_outside_licence_text():
    commit("THIRD-PARTY-NOTICES.txt.bak", "contact@" + "mail.com")
    code, out = check()
    assert code == 1 and "THIRD-PARTY-NOTICES.txt.bak:1: email" in out


def test_a_name_from_the_secret_list_fails_in_a_line_and_in_a_file_name(monkeypatch):
    commit("notes-of-Mallory.txt", "by mallory\n")
    code, out = check()
    assert code == 0 and "names are not checked" in out
    monkeypatch.setenv("PERSONAL_DATA_NAMES", "Zed, Mallory")
    code, out = check()
    assert code == 1 and "notes-of-Mallory.txt:0: personal-name" in out and "notes-of-Mallory.txt:1: personal-name" in out


def test_only_what_the_change_adds_counts_but_all_reads_every_file():
    commit("new.txt", "fine\n")
    assert check()[0] == 0
    code, out = check("--all")
    assert code == 1 and "old.txt:1: home-path" in out


def test_an_added_line_that_looks_like_a_header_is_still_read():
    commit("new.txt", "++ b/other\n/home/" + "somebody\n")
    code, out = check()
    assert code == 1 and "new.txt:2: home-path" in out
