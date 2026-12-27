#!/usr/bin/env python3
"""Check project licence boundaries, inherited sources and notices in release archives.

    python3 scripts/ci/check_ported_notices.py [--root <checkout>] [--test-mit] [--release-dir DIR]
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zlib
from pathlib import Path, PurePosixPath

TABLE = "docs/licenses.md"
RELEASE_LIST = "LICENSES/release-notices.txt"
ARCHIVES = {"lina-server"}
COLUMNS = ["Slice", "Paths", "Source", "Licence", "Notice files", "Source offer", "Ships in", "Decision"]
NOTICE_NAME = re.compile(r"^(LICEN[SC]E|NOTICE|COPYING|UNLICENSE|THIRD-PARTY|UPSTREAM|PATENTS)")
MARKER = re.compile(r"\b(vendored|adapted|ported) from\b", re.IGNORECASE)
SPDX = re.compile(r"SPDX-Licen[cs]e-Identifier:\s*([^\n]*?)\s*(?:-->|\*/)?\s*$", re.IGNORECASE)
CORE = ("core/", "apps/psyche-core/")
SUL = "LicenseRef-Sustainable-Use-1.0"
RETIRED = "LicenseRef-LINA-Module-1.1"
MIT_SHA256 = "83fb719678bf5598f0d141fb5a9afca1d30825e25498760af1cf3cd0dd5aa726"
TERMS = b"## Sustainable Use License\n"
TERMS_SHA256 = "919f3c042e934ce1f258c85c6f99f0aa57c34e20cccb023dd95b0c41ebed564e"
MIT_EXCEPTIONS = {
    "core/src/application/affection.rs",
    "core/src/application/context.rs",
    "core/src/application/friendships.rs",
    "core/src/application/inner_events.rs",
    "core/src/application/inner_layer.rs",
    "core/src/application/relationship_line.rs",
    "core/src/application/self_refiner.rs",
    "core/src/application/tastes.rs",
    "core/src/memory/impact.rs",
    "core/src/talk/bond_guard.rs",
}
ORIGIN = re.compile(
    r"\b(derived|copied|translated) from (https?://|(?:www|github|gitlab|codeberg|bitbucket)\.|[\w.-]+/[\w.-]+(?![\w.-])(?= *(?:$|[(,;@]|v?\d|under\b)))"
    r"|\blicensed under\b(?! (?:the )?LINA\b)"
    r"|(?:\bcopyright\b(?=\s*(?:\(c\)|©|(?:19|20)\d\d))|(?:\(c\)|©)(?=\s*(?:19|20)\d\d))(?!(?:\(c\)|[©\d\s,-])*LINA\b)", re.IGNORECASE)


def check_terms(root: Path, tracked: set[str]) -> list[str]:
    errors = []
    licence = root / "LICENSE"
    if "LICENSE" not in tracked or not licence.is_file() or licence.is_symlink():
        errors.append("LICENSE is missing: commit the plain MIT licence at the repository root")
    elif hashlib.sha256(licence.read_bytes()).hexdigest() != MIT_SHA256:
        errors.append("LICENSE: expected plain MIT text. Restore it and keep scope notes in README.md and docs/licenses.md.")
    for folder in CORE:
        if folder == "apps/psyche-core/" and not any(p.startswith(folder) for p in tracked):
            continue
        path = folder + "LICENSE"
        file = root / path
        if path not in tracked or not file.is_file() or file.is_symlink():
            errors.append(f"{path} is missing: commit the approved core licence")
            continue
        data = file.read_bytes()
        _, heading, body = data.partition(TERMS)
        if hashlib.sha256(heading + body).hexdigest() != TERMS_SHA256:
            errors.append(f"{path}: differs from the text the owner approved. Restore the original terms.")
        elif folder == "apps/psyche-core/" and (root / "core/LICENSE").is_file() and data != (root / "core/LICENSE").read_bytes():
            errors.append(f"{path}: copy core/LICENSE including the scope note")
    for path in sorted(MIT_EXCEPTIONS - tracked):
        errors.append(f"{path}: missing MIT exception. Check its new location and update docs/licenses.md.")
    return errors


def declarations(root: Path, path: str, text: str) -> list[tuple[int, str]]:
    result = [(n, match[1]) for n, line in enumerate(text.splitlines(), 1) if (match := SPDX.search(line))]
    if Path(path).name == "Cargo.toml":
        manifest = tomllib.loads(text)
        for section in (manifest, manifest.get("workspace", {})):
            package = section.get("package", {})
            value = package.get("license")
            if isinstance(value, str):
                result.append((1, value))
            elif value == {"workspace": True} and path.startswith(CORE):
                # The outer workspace's default grant is MIT.
                result.append((1, "MIT"))
            license_file = package.get("license-file")
            if isinstance(license_file, str):
                target = ((root / path).parent / license_file).resolve()
                if target == (root / "LICENSE").resolve():
                    result.append((1, "MIT"))
                elif target in {(root / folder / "LICENSE").resolve() for folder in CORE}:
                    result.append((1, SUL))
    elif Path(path).name == "package.json":
        value = json.loads(text).get("license")
        if isinstance(value, str):
            result.append((1, value))
    return result


def check_source(root: Path, path: str, in_row: bool) -> list[str]:
    exception = path in MIT_EXCEPTIONS
    core = path.startswith(CORE) and not exception
    expected = SUL if core else "MIT"
    try:
        text = (root / path).read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        if exception or path.startswith(("crates/cognition/", "crates/world/")) or path.endswith(".rs"):
            return [f"{path}: cannot verify licence of unreadable source"]
        return []
    try:
        names = declarations(root, path, text)
    except (tomllib.TOMLDecodeError, json.JSONDecodeError) as error:
        return [f"{path}: cannot read licence metadata: {error}"]
    if exception and (in_row or not any(n <= 2 and name == "MIT" for n, name in names)):
        return [f"{path}: keep the MIT engine exception marked in the first two lines and outside inherited slices"]
    for number, name in names:
        ids = set(re.findall(r"[\w.-]+", name))
        if RETIRED in ids or (not core and SUL in ids) or (core and "MIT" in ids):
            return [f"{path}:{number}: {name} violates the licence boundary. Use {expected} for project code."]
        if not in_row and name != expected:
            return [f"{path}:{number}: names another licence, and no row of {TABLE} holds the file"]
    if not in_row:
        engine_source = path.startswith("crates/") and path.endswith(".rs")
        for number, line in enumerate(text.splitlines(), 1):
            if engine_source and line.startswith("//") and "Sustainable Use License 1.0" in line:
                return [f"{path}:{number}: keep the original credit but mark the engine copy as MIT"]
            if MARKER.search(line) or ORIGIN.search(line):
                return [f"{path}:{number}: names another source or licence, and no row of {TABLE} holds the file"]
    return []


def check_mit_workspace(root: Path, tracked: list[str], run_tests: bool) -> list[str]:
    """Check the engines and slot with neither core directory on disk."""
    with tempfile.TemporaryDirectory(prefix="psyche-mit-") as directory:
        workspace = Path(directory).resolve()
        for path in tracked:
            if not path.startswith(("crates/", "contracts/")) and path not in {
                "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml", "LICENSE",
            }:
                continue
            target = workspace / path
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / path, target, follow_symlinks=False)

        manifest = (root / "Cargo.toml").read_text(encoding="utf-8")
        # Keep workspace inheritance and future members intact. A dependency on the
        # missing application must still fail, so only remove its membership.
        members = tomllib.loads(manifest).get("workspace", {}).get("members", [])
        if "apps/psyche-core" in members:
            members.remove("apps/psyche-core")
            manifest = re.sub(r"(?m)^[ \t]*members\s*=\s*\[[^]]*\]", f"members = {json.dumps(members)}", manifest, count=1)
        (workspace / "Cargo.toml").write_text(manifest, encoding="utf-8")
        metadata = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
            cwd=workspace, capture_output=True, text=True,
        )
        if metadata.returncode:
            return [f"Cannot load the workspace without Psyche Core: {metadata.stderr.strip()}"]
        packages = json.loads(metadata.stdout)["packages"]
        if not packages:
            return ["No MIT workspace members found without Psyche Core"]
        errors = [
            f"{Path(package['manifest_path']).relative_to(workspace)}: declare the MIT licence for {package['name']}"
            for package in packages if package["license"] != "MIT"
        ]
        if run_tests and not errors:
            # Removing the application lets Cargo prune its packages from the copy of Cargo.lock.
            # A shared target can reuse binaries with CARGO_MANIFEST_DIR pointing at a deleted copy.
            for command in (["check", "--all-targets"], ["test", "--locked"]):
                if subprocess.run(["cargo", *command, "--workspace", "--target-dir", "target"], cwd=workspace).returncode:
                    return [f"cargo {command[0]} failed without the core directories"]
        return errors


def check_archive(root: Path, file: Path, carried: dict[str, set[str]]) -> list[str]:
    """Read the finished tarball without extracting the release payload."""
    name = file.name.removesuffix(".tar.gz")
    kind = next((a for a in ARCHIVES if name == a or name.startswith(a + "-")), None)
    if not kind or name == file.name or file.is_symlink() or not file.is_file():
        return [f"{file}: expected a .tar.gz file named for one of {sorted(ARCHIVES)}"]

    licences = PurePosixPath(name, "licenses")
    expected: dict[PurePosixPath, Path | None] = {licences / path: root / path for path in carried[kind]}
    if kind == "lina-server":
        # Generated from Cargo.lock at release time, with no repository copy.
        expected[licences / "CRATE-NOTICES.txt"] = None

    directories = {parent for notice in expected for parent in notice.parents}
    errors, seen = [], set()
    try:
        with gzip.open(file, "rb") as stream, tarfile.open(fileobj=stream, mode="r|") as archive:
            for member in archive:
                path = PurePosixPath(member.name)
                if not path.parts or path.parts[0] != name or ".." in path.parts:
                    return [f"{file}: keep {member.name!r} under {name}/"]
                if path not in expected:
                    if path in directories and not member.isdir():
                        return [f"{file}: expected a directory at {path}"]
                    continue
                if path in seen or not member.isfile():
                    return [f"{file}: include {path} exactly once as a regular file"]
                seen.add(path)
                source = expected[path]
                if source is None:
                    if not any(line.strip() for line in archive.extractfile(member)):
                        errors.append(f"{file}: regenerate the empty {path} with cargo-about")
                elif member.size != source.stat().st_size or archive.extractfile(member).read() != source.read_bytes():
                    errors.append(f"{file}: {path} differs from {source.relative_to(root)}")
            # Tar stops at its end marker. Read through the gzip trailer to catch truncation.
            while stream.read(65536):
                pass
    except (OSError, EOFError, tarfile.TarError, zlib.error) as error:
        return [f"{file}: cannot verify release notices: {error}"]
    errors.extend(f"{file}: missing {path}" for path in sorted(expected.keys() - seen))
    return errors


def check(root: Path, *, test_mit: bool = False, release_dir: Path | None = None) -> list[str]:
    table = root / TABLE
    if not table.is_file():
        return [f"{TABLE} is missing: it holds one row for each inherited source"]
    tracked = [p for p in subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, text=True, encoding="utf-8", check=True
    ).stdout.split("\0") if p]
    tables, current = [], []
    for line in table.read_text(encoding="utf-8").splitlines():
        if line.startswith("|"):
            current.append([c.strip() for c in line.strip().strip("|").split("|")])
        elif current:
            tables.append(current)
            current = []
    if current:
        tables.append(current)

    quoted = lambda cell: re.findall(r"`([^`]+)`", cell)
    errors, covered, named_notices, shipped, slices = [], [], set(), {}, 0
    for rows in tables:
        head, body = rows[0], rows[2:]
        if head[0] == "Path":
            covered += [p for row in body for p in quoted(row[0])]
        if head != COLUMNS:
            continue
        for row in body:
            slices += 1
            name = row[0] or "(a row with no name)"
            if len(row) != len(COLUMNS) or not all(row):
                errors.append(f"{TABLE}: the row {name} has an empty or missing cell")
                continue
            paths, notices, ships = quoted(row[1]), quoted(row[4]), quoted(row[6])
            if not paths:
                errors.append(f"{TABLE}: the row {name} names no path")
            if not notices:
                errors.append(f"{TABLE}: the row {name} names no notice file")
            errors.extend(f"{TABLE}: the row {name} names {p}, which does not exist" for p in paths + notices if not (root / p).exists())
            if (set(ships) - ARCHIVES) or (not ships and row[6] != "repository only"):
                errors.append(f"{TABLE}: the row {name} ships in {row[6]!r}; use {sorted(ARCHIVES)} or 'repository only'")
            covered += paths
            named_notices.update(notices)
            for archive in ships:
                shipped.setdefault(archive, set()).update(notices)
    if not slices:
        errors.append(f"{TABLE}: no table with the columns {' | '.join(COLUMNS)}")

    in_slice = lambda path: any(path == c or (c.endswith("/") and path.startswith(c)) for c in covered)
    errors.extend(check_terms(root, set(tracked)))
    if "Cargo.toml" in tracked:
        try:
            errors.extend(check_mit_workspace(root, tracked, test_mit))
        except (OSError, tomllib.TOMLDecodeError) as error:
            errors.append(f"Cannot check the MIT workspace: {error}")
    elif test_mit:
        errors.append("Cargo.toml is missing: cannot test the MIT workspace")
    own = {"lina-server": {"core/LICENSE"}}

    carried, all_carried, release = {}, set(), root / RELEASE_LIST
    if not release.is_file():
        errors.append(f"{RELEASE_LIST} is missing: it lists the files each release archive carries")
    else:
        for line in release.read_text(encoding="utf-8").splitlines():
            if not line.strip() or line.startswith("#"):
                continue
            path, *archives = line.split()
            if not (root / path).is_file():
                errors.append(f"{RELEASE_LIST}: {path} does not exist")
            if not archives or set(archives) - ARCHIVES:
                errors.append(f"{RELEASE_LIST}: {path} needs archives out of {sorted(ARCHIVES)}")
            all_carried.add(path)
            for archive in archives:
                carried.setdefault(archive, set()).add(path)
        for archive in sorted(ARCHIVES):
            for path in sorted(({"LICENSE"} | own.get(archive, set()) | shipped.get(archive, set())) - carried.get(archive, set())):
                errors.append(f"{RELEASE_LIST}: the archive {archive} must carry {path} ({TABLE})")

    for path in tracked:
        in_row = in_slice(path)
        if path.startswith("LICENSES/"):
            if path != RELEASE_LIST and path not in named_notices and path not in all_carried:
                errors.append(f"{path}: no row of {TABLE} names it as a notice file")
            continue
        if path in {"core/LICENSE", "apps/psyche-core/LICENSE"}:
            continue
        if not in_row and NOTICE_NAME.match(Path(path).name):
            errors.append(f"{path}: a licence, notice or source-record file outside every row of {TABLE}")
            continue
        errors.extend(check_source(root, path, in_row))
    if release_dir is not None and not errors:
        try:
            files = sorted(release_dir.iterdir())
        except OSError as error:
            return [f"{release_dir}: cannot list release archives: {error}"]
        if not files:
            return [f"{release_dir}: no release archives to check"]
        for file in files:
            errors.extend(check_archive(root, file, carried))
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--test-mit", action="store_true", help="also build and test without either core directory")
    parser.add_argument("--release-dir", type=Path, help="also verify every .tar.gz in a directory of release archives")
    args = parser.parse_args()
    errors = check(args.root, test_mit=args.test_mit, release_dir=args.release_dir)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(f"\n{len(errors)} problem(s). How to add a slice: {TABLE}, 'Adding a slice'.", file=sys.stderr)
    return 1 if errors else 0

if __name__ == "__main__":
    sys.exit(main())
