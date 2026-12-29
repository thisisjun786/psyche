#!/usr/bin/env python3
"""Find and apply a newer minor version of the PostgreSQL that Psyche ships.

    python3 scripts/ci/postgres_minor.py check
    python3 scripts/ci/postgres_minor.py apply 18.8 <SHA-256 of the .tar.bz2>

`check` writes `version` and `sha256` to GITHUB_OUTPUT, both empty when the shipped version is the newest. It fails when
PostgreSQL no longer supports this major version. `apply` changes versions.env and the years in the copied licence, and
fails when the licence changed in any other way. Neither ever moves to another major version.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SERVER = "crates/storage/postgres/server"
VERSIONS = "https://www.postgresql.org/versions.json"
SOURCE = "https://ftp.postgresql.org/pub/source/v{version}/postgresql-{version}.tar.bz2"
VERSION = re.compile(r"[1-9]\d*\.\d+")
SHA256 = re.compile(r"[0-9a-f]{64}")


class Refused(Exception):
    pass


def fetch(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=60) as answer:
        return answer.read()


def shipped(root: Path) -> str:
    found = re.search(r"^PG_VERSION=\$\{PG_VERSION:-(.+)\}$", (root / SERVER / "versions.env").read_text(), re.M)
    if not found or not VERSION.fullmatch(found[1]):
        raise Refused(f"{SERVER}/versions.env names no PostgreSQL version")
    return found[1]


def newer(current: str, versions: object) -> str | None:
    """The newest minor version of the same major version, if it is not the current one."""
    major, minor = current.split(".")
    rows = [row for row in versions if row["major"] == major]
    if len(rows) != 1:
        raise Refused(f"the list of versions has {len(rows)} rows for PostgreSQL {major}")
    [row] = rows
    if row["supported"] is not True:
        raise Refused(f"PostgreSQL {major} gets no more security fixes (since {row['eolDate']}); move to a newer major version")
    latest = int(row["latestMinor"])
    return f"{major}.{latest}" if latest > int(minor) else None


def check(root: Path) -> dict[str, str]:
    current = shipped(root)
    version = newer(current, json.loads(fetch(VERSIONS)))
    if version is None:
        print(f"PostgreSQL {current} is the newest minor version")
        return {"version": "", "sha256": ""}
    url = SOURCE.format(version=version)
    sums = fetch(url + ".sha256").decode().split()
    if len(sums) != 2 or not SHA256.fullmatch(sums[0]) or sums[1] != url.rsplit("/", 1)[1]:
        raise Refused(f"unexpected checksum file for PostgreSQL {version}")
    print(f"PostgreSQL {version} replaces {current}")
    return {"version": version, "sha256": sums[0]}


def set_version(text: str, version: str, sha256: str) -> str:
    """A new release starts at package revision 1."""
    for name, value in (("PG_VERSION", version), ("PG_SHA256", sha256), ("PACKAGE_REVISION", "1")):
        text, count = re.subn(rf"^{name}=\$\{{{name}:-.+\}}$", f"{name}=${{{name}:-{value}}}", text, flags=re.M)
        if count != 1:
            raise Refused(f"{SERVER}/versions.env must set {name} once")
    return text


def apply(root: Path, version: str, sha256: str) -> None:
    current = shipped(root)
    if not VERSION.fullmatch(version) or not SHA256.fullmatch(sha256):
        raise Refused("expected a version such as 18.8 and a SHA-256 in lower case")
    old, new = ([int(part) for part in text.split(".")] for text in (current, version))
    if new[0] != old[0] or new[1] <= old[1]:
        raise Refused(f"PostgreSQL {version} is not a later minor version of {current}")
    source = fetch(SOURCE.format(version=version))
    if hashlib.sha256(source).hexdigest() != sha256:
        raise Refused(f"SHA256 mismatch for PostgreSQL {version}")
    server = root / SERVER
    licence = server / "licenses/PostgreSQL.txt"
    reviewed = licence.read_bytes()
    with tempfile.TemporaryDirectory() as work:
        archive, postgres, vector = Path(work, "pg.tar.bz2"), Path(work, "postgres"), Path(work, "vector")
        archive.write_bytes(source)
        for folder in (postgres, vector):
            folder.mkdir()
        with tarfile.open(archive, "r:bz2") as tar:
            (postgres / "COPYRIGHT").write_bytes(tar.extractfile(f"postgresql-{version}/COPYRIGHT").read())
        # pgvector does not change here.
        (vector / "LICENSE").write_bytes((server / "licenses/pgvector.txt").read_bytes())
        result = subprocess.run(["bash", server / "notices.sh", "--update-licences", postgres, vector])
    if result.returncode:
        # Otherwise the next attempt would compare the new text with itself.
        licence.write_bytes(reviewed)
        raise Refused(f"the PostgreSQL licence needs a review by a person: copy it with {SERVER}/notices.sh "
                      "--update-licences, review the diff, and apply the version again")
    file = server / "versions.env"
    file.write_text(set_version(file.read_text(), version, sha256))
    print(f"changed {SERVER} from PostgreSQL {current} to {version}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=REPO)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check")
    change = commands.add_parser("apply")
    change.add_argument("version")
    change.add_argument("sha256")
    args = parser.parse_args()
    try:
        if args.command == "apply":
            apply(args.root, args.version, args.sha256)
        else:
            found = check(args.root)
            if output := os.environ.get("GITHUB_OUTPUT"):
                with open(output, "a", encoding="utf-8") as stream:
                    stream.writelines(f"{name}={value}\n" for name, value in found.items())
    except (Refused, OSError, KeyError, TypeError, ValueError, tarfile.TarError) as error:
        print(f"::error::{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
