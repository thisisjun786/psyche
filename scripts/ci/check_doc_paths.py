"""Check repository paths in contributor guides without running commands or fetching links."""

from __future__ import annotations

import argparse
import re
import subprocess
from collections.abc import Iterator
from pathlib import Path
from urllib.parse import unquote


FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
TOKEN = re.compile(
    r"(?P<ticks>`+)(?P<span>.+?)(?P=ticks)(?!`)"
    r'|(?:\]\(\s*|^ {0,3}\[[^]]+\]:\s*)(?:<(?P<angled>[^>]+)>|(?P<link>(?:\\.|[^\s()\\]|\([^()]*\))+))'
    r"""|<(?:a|img)\s+[^>]*?\b(?:href|src)=["'](?P<html>[^"']+)["']""",
    re.IGNORECASE,
)
COMPONENTS = re.compile(r"[\w.-]+(?:/[\w.-]+)*/?")
ESCAPE = re.compile(r"\\([!-/:-@\[-`{-~])")
LOCATION = re.compile(r":\d+(?::\d+)?$")


def references(text: str) -> Iterator[tuple[int, str, bool]]:
    fence = ""
    comment = False
    for number, line in enumerate(text.splitlines(), 1):
        if fence:
            if re.fullmatch(r" {0,3}" + fence[0] + "{" + str(len(fence)) + r",}\s*", line):
                fence = ""
            continue
        if not comment and (opening := FENCE.match(line)):
            fence = opening[1]
            continue
        if comment:
            _, end, line = line.partition("-->")
            comment = not end
        line = re.sub(r"<!--.*?-->", "", line)
        if "<!--" in line:
            line = line.partition("<!--")[0]
            comment = True
        for token in TOKEN.finditer(line):
            span = token["span"]
            raw = span or token["angled"] or token["link"] or token["html"]
            if token["angled"] or token["link"]:
                raw = ESCAPE.sub(r"\1", raw)
            # In code a question mark is a pattern, which COMPONENTS refuses below. In a link it starts a query.
            path = unquote(re.split("#" if span else r"[?#]", raw, maxsplit=1)[0])
            if not path or path.startswith(("/", "~", "$")) or any(c in path for c in "*<>"):
                continue
            if span:
                path = LOCATION.sub("", path)
                if "/" not in path or not COMPONENTS.fullmatch(path):
                    continue
            elif re.match(r"^[a-zA-Z][\w+.-]*:", path):
                continue
            yield number, path, bool(span)


def is_guide(file: Path, audit: bool) -> bool:
    if file.name in {"AGENTS.md", "README.md"}:
        return True
    if file.suffix != ".md":
        return False
    if file.parts[:2] in {("docs", "core"), ("docs", "development")}:
        return True
    return audit and file.as_posix().startswith(("docs/decisions/", "docs/MANIFESTO", "docs/ARCHITECTURE"))


def looks_local(path: str, root: Path, folder: Path) -> bool:
    """Distinguish bare names like provider/model from repository directories."""
    first = path.split("/", 1)[0]
    if first.endswith("_HOME"):
        return False
    return (
        path.endswith("/")
        or bool(Path(path).suffix)
        or first in {".", "..", "src", "crates"}
        or (root / first).is_dir()
        or (folder / first).is_dir()
        # A former top-level crate can still be named in an extensionless path.
        or (root / "crates" / first).is_dir()
    )


def check(root: Path, audit: bool = False) -> int:
    root = root.resolve()
    files = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=root
    ).decode("utf-8", "surrogateescape").split("\0")
    guides = sorted(Path(name) for name in files if name and is_guide(Path(name), audit))
    checked = missing = 0
    for file in guides:
        guide = root / file
        if guide.is_symlink() or not guide.is_file():
            continue
        for line, path, span in references(guide.read_text(encoding="utf-8")):
            local = (guide.parent / path).resolve()
            if not local.is_relative_to(root):
                continue
            if span and not looks_local(path, root, guide.parent):
                continue
            checked += 1
            targets = [local]
            if not path.startswith(("./", "../")):
                targets.append((root / path).resolve())
            if not any(p.is_relative_to(root) and (p.is_dir() if path.endswith("/") else p.exists()) for p in targets):
                print(f"{file}:{line}: {path}")
                missing += 1
    print(f"check_doc_paths: {len(guides)} guides, {checked} paths, {missing} missing")
    if missing:
        print("Update the path relative to the guide or repository root, or remove the obsolete reference.")
    return int(missing != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--audit", action="store_true", help="also inspect decisions, architecture and manifesto")
    args = parser.parse_args()
    return check(args.root, args.audit)


if __name__ == "__main__":
    raise SystemExit(main())
