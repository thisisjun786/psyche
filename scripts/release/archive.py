#!/usr/bin/env python3
"""Pack Psyche with everything it needs to run, or add a product's parts to that archive.

    archive.py build --target TARGET --programs DIR --postgres DIR --notices DIR --out DIR
    archive.py extend ARCHIVE --name NAME --version VERSION --parts DIR --out DIR

Every archive holds one folder. `psyche-archive.json` in it lists each file with its SHA-256. `psyche update` replaces
exactly that folder, so the checksum of the list stands for all of it. The same input gives the same bytes.

A product adds files under names that Psyche does not use. It never changes one of Psyche's own.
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
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LIST = "psyche-archive.json"
FORMAT = 1
PROGRAMS = ("psyche", "psyche-worker", "psyche-terminal")
TARGETS = ("linux-x86_64", "linux-arm64", "macos-arm64")
NOISE = {".DS_Store"}
NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
README = """\
Psyche {version} for {target}, with PostgreSQL {postgres}.

Keep this folder together. You can rename it and move it anywhere this user can
write, because an update replaces the folder as a whole. Your own files belong
elsewhere. The path must not contain $, `, ", \\ or a comma.

  export PSYCHE_SEAT_POSTGRES=managed    # or the address of a running server
  ./psyche start                         # "database ready", then "core ready"
  ./psyche-terminal
  ./psyche stop

Data is kept in PSYCHE_HOME, by default ~/.psyche. Once backups are set up with
PSYCHE_RECOVERY, update with "psyche update FOLDER SHA256" and go back with
"psyche rollback". FOLDER is a newer unpacked archive and SHA256 the published
checksum of its psyche-archive.json.

Psyche is free software under AGPL-3.0-only. Its source is at
https://github.com/thisisjun786/psyche. Licences are in licenses/ and postgres/licenses/.
"""


class Refused(Exception):
    pass


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def entries(folder: Path) -> dict[str, dict]:
    """Describe every file below folder in the form that `psyche update` checks."""
    found = {}
    for path in sorted(folder.rglob("*")):
        name = path.relative_to(folder).as_posix()
        if name == LIST or path.name in NOISE:
            continue
        if path.is_symlink():
            link = path.readlink()
            if len(link.parts) != 1 or link.name in ("", "..") or not path.exists():
                raise Refused(f"{path}: a link must name a file in the same folder")
            found[name] = {"link": str(link)}
        elif path.is_file():
            found[name] = {"sha256": digest(path), "executable": bool(path.stat().st_mode & 0o111)}
        elif not path.is_dir():
            raise Refused(f"{path}: not a regular file")
    return found


def pack(folder: Path, out: Path, about: dict[str, str], released: bool = False) -> Path:
    """Write the list and the archive. Nothing appears in out before all checks have passed."""
    listed = {"format": FORMAT, **about, "files": entries(folder)}
    (folder / LIST).write_text(json.dumps(listed, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    ready = folder.parent / "ready"
    ready.mkdir()
    archive = ready / f"{folder.name}.tar.gz"

    def normalize(entry: tarfile.TarInfo) -> tarfile.TarInfo | None:
        if Path(entry.name).name in NOISE:
            return None
        entry.uid = entry.gid = entry.mtime = 0
        entry.uname = entry.gname = ""
        entry.mode = 0o755 if entry.isdir() or entry.issym() or entry.mode & 0o111 else 0o644
        return entry

    with archive.open("wb") as raw, gzip.GzipFile("", "wb", fileobj=raw, mtime=0) as stream, \
            tarfile.open(fileobj=stream, mode="w", format=tarfile.GNU_FORMAT) as tar:
        tar.add(folder, folder.name, filter=normalize)
    if released:
        subprocess.run([sys.executable, REPO / "scripts/ci/check_ported_notices.py", "--release-dir", ready], check=True)
    out.mkdir(parents=True, exist_ok=True)
    sums = f"{digest(archive)}  {archive.name}\n{digest(folder / LIST)}  {folder.name}/{LIST}\n"
    (out / f"{folder.name}.sha256").write_text(sums, encoding="utf-8")
    shutil.move(archive, out / archive.name)
    return out / archive.name


def build(target: str, programs: Path, postgres: Path, notices: Path, out: Path) -> Path:
    server = json.loads((postgres / "manifest.json").read_text(encoding="utf-8"))
    if server["target"] != target:
        raise Refused(f"{postgres}: built for {server['target']}, not {target}")
    answer = subprocess.run([programs / "psyche", "--version"], capture_output=True, text=True, check=True, env={}).stdout
    version = answer.removeprefix("psyche ").strip()
    if not NAME.fullmatch(version):
        raise Refused(f"unexpected version {version!r}")
    release = f"{server['postgres_version']}-{server['package_revision']}"
    with tempfile.TemporaryDirectory() as work:
        folder = Path(work, f"psyche-{version}-{target}")
        folder.mkdir()
        for name in PROGRAMS:
            shutil.copy2(programs / name, folder / name)
        shutil.copytree(postgres, folder / "postgres", symlinks=True)
        subprocess.run(["bash", REPO / "scripts/release/add_notices.sh", "psyche", folder], check=True)
        shutil.copytree(notices, folder / "licenses", dirs_exist_ok=True)
        (folder / "README.txt").write_text(
            README.format(version=version, target=target, postgres=server["postgres_version"]), encoding="utf-8")
        about = {"name": "psyche", "version": version, "psyche": version, "postgres": release, "target": target}
        return pack(folder, out, about, released=True)


def extend(base: Path, name: str, version: str, parts: Path, out: Path) -> Path:
    if not NAME.fullmatch(name) or not NAME.fullmatch(version):
        raise Refused("use letters, digits, dots, hyphens and underscores in the name and the version")
    with tempfile.TemporaryDirectory() as work:
        with tarfile.open(base, "r:gz") as tar:
            tar.extractall(Path(work, "base"), filter="data")
        [unpacked] = Path(work, "base").iterdir()
        listed = json.loads((unpacked / LIST).read_text(encoding="utf-8"))
        if listed["format"] != FORMAT or listed["files"] != entries(unpacked):
            raise Refused(f"{base}: does not match its own list")
        folder = unpacked.rename(Path(work, f"{name}-{version}-{listed['target']}"))
        own = {path.split("/")[0].casefold() for path in listed["files"]} | {LIST}
        added = sorted(entry for entry in parts.iterdir() if entry.name not in NOISE)
        if not added:
            raise Refused(f"{parts}: holds no parts to add")
        for entry in added:
            # Some file systems do not distinguish case, so neither does this.
            if entry.name.casefold() in own:
                raise Refused(f"{entry}: Psyche already has a part of this name")
            if entry.is_dir() and not entry.is_symlink():
                shutil.copytree(entry, folder / entry.name, symlinks=True)
            else:
                shutil.copy2(entry, folder / entry.name, follow_symlinks=False)
        about = {key: listed[key] for key in ("psyche", "postgres", "target")}
        return pack(folder, out, {"name": name, "version": version, **about})


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    one = commands.add_parser("build", help="pack the built programs, PostgreSQL and the notices")
    one.add_argument("--target", choices=TARGETS, required=True)
    one.add_argument("--programs", type=Path, required=True, help="the folder with " + ", ".join(PROGRAMS))
    one.add_argument("--postgres", type=Path, required=True, help="the unpacked server archive")
    one.add_argument("--notices", type=Path, required=True, help="notices generated for this build")
    two = commands.add_parser("extend", help="add a product's parts to a finished archive")
    two.add_argument("archive", type=Path)
    two.add_argument("--name", required=True)
    two.add_argument("--version", required=True)
    two.add_argument("--parts", type=Path, required=True, help="each entry of this folder is added at the top")
    for command in (one, two):
        command.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.command == "build":
            archive = build(args.target, args.programs, args.postgres, args.notices, args.out)
        else:
            archive = extend(args.archive, args.name, args.version, args.parts, args.out)
    except (Refused, OSError, KeyError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"archive: {error}", file=sys.stderr)
        return 1
    print(archive)
    return 0


if __name__ == "__main__":
    sys.exit(main())
