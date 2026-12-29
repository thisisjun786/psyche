#!/usr/bin/env python3
"""Check workspace formatting and loose integration test files in Psyche Core.

Cargo follows module declarations. Check newly added files even before a test
entry point imports them.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import tomllib
from pathlib import Path


def core_edition(root: Path) -> str:
    manifest = root / "apps" / "psyche-core" / "Cargo.toml"
    if not manifest.is_file():
        raise RuntimeError(f"missing {manifest}")
    data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    edition = data.get("package", {}).get("edition")
    if edition == {"workspace": True}:
        workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
        edition = workspace.get("package", {}).get("edition")
    if not isinstance(edition, str) or not edition:
        raise RuntimeError(f"missing [package].edition in {manifest}")
    return edition


def test_files(root: Path) -> list[Path]:
    test_dir = root / "apps" / "psyche-core" / "tests"
    if not test_dir.is_dir():
        raise RuntimeError(f"missing {test_dir}")
    files = sorted(test_dir.rglob("*.rs"))
    if not files:
        raise RuntimeError(f"no .rs files found under {test_dir}")
    return [path.relative_to(root) for path in files]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository checkout root",
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()

    try:
        edition = core_edition(root)
        files = test_files(root)
    except RuntimeError as error:
        print(f"check_rust_fmt: {error}", file=sys.stderr)
        return 1

    cargo_fmt = subprocess.run(["cargo", "fmt", "--all", "--", "--check"], cwd=root, check=False)
    test_fmt = subprocess.run(
        ["rustfmt", "--check", "--edition", edition, "--config", "skip_children=true", *(str(path) for path in files)],
        cwd=root,
        check=False,
    )
    return 0 if cargo_fmt.returncode == 0 and test_fmt.returncode == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
