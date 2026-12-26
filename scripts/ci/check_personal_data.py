"""Fail when a change adds a secret, or data that belongs to a person's machine or account and not to the project.

Usage: check_personal_data.py --base <commit>   the lines a pull request adds, and the names of its files
       check_personal_data.py --all             every tracked file (once, before the first push)

The forms are a home folder, a host name, an email address, an account, a private key and the tokens of common services.
Names have no form, so PERSONAL_DATA_NAMES lists them (comma separated, a repository secret: a variable would print them
in the logs). A pull request from a fork gets no secret. There only the names are skipped, and the run says so.
A finding names the file, the line and the rule. It never prints what it found.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
from collections.abc import Callable, Iterable, Iterator

ACCOUNTS = {"code-yeongyu", "lina-system", "nousresearch", "sponsors"}
PLACEHOLDERS = {"user", "users", "username", "me", "you", "u", "x", "example", "alice", "bob", "test", "tester", "runner", "public"}
EXAMPLE_HOST = re.compile(r"(?:^|\.)(?:example\.(?:com|org|net)|example|test|invalid|localhost)$", re.IGNORECASE)


def _not_a_placeholder(match: re.Match[str]) -> bool:
    return match[1].lower() not in PLACEHOLDERS


def _not_a_known_account(match: re.Match[str]) -> bool:
    return match[1].lower() not in ACCOUNTS


def _a_real_address(match: re.Match[str]) -> bool:
    return not EXAMPLE_HOST.search(match[1]) and match[0].lower() not in {"git@github.com", "noreply@github.com"}


Rule = tuple[re.Pattern[str], Callable[[re.Match[str]], bool]]
RULES: dict[str, Rule] = {
    "home-path": (re.compile(r"(?<![\w.-])/(?:home|Users)/([\w.-]+)"), _not_a_placeholder),
    "windows-home-path": (re.compile(r"\b[A-Z]:[\\/]+Users[\\/]+([\w.-]+)", re.IGNORECASE), _not_a_placeholder),
    # "-server" and "-pc", which LINA's check has too, name programs and Rust targets in the runtime.
    "machine-hostname": (re.compile(
        r"\b(?:[a-z0-9][a-z0-9-]*\.(?:lan|home\.arpa|[a-z0-9-]+\.ts\.net)|[a-z0-9]+-[a-z0-9-]*\.local"
        r"|[a-z0-9][a-z0-9-]*-(?:macbook|imac|mac-mini|mac-studio|thinkpad|laptop|workstation)|DESKTOP-[A-Z0-9]{7})\b", re.IGNORECASE),
        lambda match: True),
    "email": (re.compile(r"\b[\w.%+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b"), _a_real_address),
    "github-profile": (re.compile(
        r"\bhttps?://(?:www\.)?github\.com/([A-Za-z0-9][A-Za-z0-9-]{0,38})/?(?![\w/-])", re.IGNORECASE), _not_a_known_account),
    "private-key": (re.compile(r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY-----(?!\\n\.\.\.)"), lambda match: True),
    "service-token": (re.compile(
        r"\b(?:gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{60,}|sk-(?:ant|proj)-[\w-]{40,}|AKIA[0-9A-Z]{16}"
        r"|xox[abprs]-[0-9A-Za-z-]{20,}|AIza[\w-]{35})\b"), lambda match: True),
}

Line = tuple[str, int, str]


def rules(names: str) -> dict[str, Rule]:
    found = [re.escape(name.strip()) for name in names.split(",") if len(name.strip()) >= 2]
    named = {"personal-name": (re.compile(rf"(?<!\w)(?:{'|'.join(found)})(?!\w)", re.IGNORECASE), lambda match: True)} if found else {}
    return RULES | named


def licence_text(file: str) -> bool:
    name = file.rpartition("/")[2]
    return (file.startswith("LICENSES/") or name.startswith(("LICENSE", "NOTICE"))
            or name in {"THIRD-PARTY-NOTICES.txt", "TEST-DATA-NOTICES.txt"})


def findings(lines: Iterable[Line], names: str = "") -> list[str]:
    active = rules(names)
    return [f"{file}:{number}: {rule}" for file, number, text in lines for rule, (pattern, counts) in active.items()
            if any(counts(match) for match in pattern.finditer(text))
            and not (rule == "email" and number and licence_text(file))]


def git(*args: str) -> str:
    return subprocess.run(["git", "-c", "core.quotePath=false", *args], check=True, capture_output=True).stdout.decode("utf-8", "replace")


def added(base: str) -> Iterator[Line]:
    file, number, header = "", 0, False
    for line in git("diff", "--unified=0", "--no-color", "--no-ext-diff", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", base, "HEAD").split("\n"):
        if line.startswith("diff --git "):
            header = True
        elif header and line.startswith("+++ b/"):
            file = line.removeprefix("+++ b/").rstrip("\t")
        elif line.startswith("@@ "):
            header, number = False, int(re.match(r"@@ -\S+ \+(\d+)", line)[1])
        elif not header and line.startswith("+"):
            yield file, number, line[1:]
            number += 1
    for name in git("diff", "--name-only", "--no-renames", "--diff-filter=A", "-z", base, "HEAD").split("\0"):
        yield name, 0, name


def tracked() -> Iterator[Line]:
    for line in git("ls-files", "-z").split("\0"):
        yield line, 0, line
    for entry in git("grep", "-I", "-n", "-z", "--full-name", "-e", "", "HEAD").split("\n"):
        if entry.count("\0") >= 2:
            file, number, text = entry.split("\0", 2)
            yield file.removeprefix("HEAD:"), int(number), text


def main() -> int:
    parser = argparse.ArgumentParser()
    what = parser.add_mutually_exclusive_group(required=True)
    what.add_argument("--base")
    what.add_argument("--all", action="store_true")
    args = parser.parse_args()
    names = os.environ.get("PERSONAL_DATA_NAMES", "")
    if not names.strip():
        print("PERSONAL_DATA_NAMES is empty, as in a pull request from a fork, so names are not checked.")
    found = findings(tracked() if args.all else added(args.base), names)
    for line in found:
        print(f"::error::{line}")
    if found:
        print(f"{len(found)} finding(s). Take the data out. A secret that was pushed is no longer one: revoke it.")
        return 1
    print("No secret and no personal data.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
