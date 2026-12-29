"""Psyche's own archive, what a product adds to it, and the watch over its PostgreSQL."""

from __future__ import annotations

import bz2
import hashlib
import io
import json
import shutil
import sys
import tarfile
from pathlib import Path

import pytest
from ruamel.yaml import YAML

REPO = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(REPO / "scripts/release"), str(REPO / "scripts/ci")]

import archive
import postgres_minor as minor


def _workflow(name: str) -> dict:
    return YAML(typ="safe").load((REPO / ".github/workflows" / f"{name}.yml").read_text(encoding="utf-8"))


@pytest.fixture
def ready(tmp_path):
    """Small stand-ins for the programs, PostgreSQL and the generated notices."""
    for name in archive.PROGRAMS:
        program = tmp_path / "programs" / name
        program.parent.mkdir(exist_ok=True)
        program.write_text(f"#!/bin/sh\necho '{name} 1.2.3'\n")
        program.chmod(0o755)
    library = tmp_path / "postgres/lib/libpq.so.5"
    library.parent.mkdir(parents=True)
    library.write_text("library")
    (library.parent / "libpq.so").symlink_to("libpq.so.5")
    (tmp_path / "postgres/manifest.json").write_text(json.dumps(
        {"target": "linux-arm64", "postgres_version": "18.7", "package_revision": "2"}))
    (tmp_path / "notices").mkdir()
    (tmp_path / "notices/CRATE-NOTICES.txt").write_text("Rust dependencies\n")
    return tmp_path


def _build(ready: Path, out: str) -> Path:
    return archive.build("linux-arm64", ready / "programs", ready / "postgres", ready / "notices", ready / out)


def _unpack(file: Path, to: Path) -> Path:
    with tarfile.open(file) as tar:
        tar.extractall(to, filter="data")
    [folder] = to.iterdir()
    return folder


def test_one_archive_holds_everything_and_the_same_input_gives_the_same_bytes(ready):
    first = _build(ready, "one")
    assert first.name == "psyche-1.2.3-linux-arm64.tar.gz"
    (ready / "postgres/lib/.DS_Store").write_text("noise")
    assert _build(ready, "two").read_bytes() == first.read_bytes()

    folder = _unpack(first, ready / "unpacked")
    assert folder.name == "psyche-1.2.3-linux-arm64"
    listed = json.loads((folder / archive.LIST).read_text())
    assert listed["files"] == archive.entries(folder)
    assert {*archive.PROGRAMS, "postgres/lib/libpq.so.5", "licenses/LICENSE", "licenses/CRATE-NOTICES.txt",
            "README.txt"} <= listed["files"].keys()
    assert listed["files"]["postgres/lib/libpq.so"] == {"link": "libpq.so.5"}
    assert listed["files"]["psyche"]["executable"] and not listed["files"]["README.txt"]["executable"]
    assert (listed["psyche"], listed["postgres"], listed["target"]) == ("1.2.3", "18.7-2", "linux-arm64")
    # The published checksums cover the download and what `psyche update` asks for.
    sums = dict(reversed(line.split("  ")) for line in (first.parent / f"{folder.name}.sha256").read_text().splitlines())
    assert sums == {first.name: archive.digest(first), f"{folder.name}/{archive.LIST}": archive.digest(folder / archive.LIST)}


def test_a_product_adds_its_parts_and_leaves_psyches_alone(ready):
    base = _build(ready, "base")
    parts = ready / "parts"
    (parts / "shop/licenses").mkdir(parents=True)
    (parts / "shop/settings.json").write_text("{}")
    (parts / "print-shop").write_text("#!/bin/sh\n")
    (parts / "print-shop").chmod(0o755)
    out = archive.extend(base, "print-shop", "7.0", parts, ready / "out")
    assert out.name == "print-shop-7.0-linux-arm64.tar.gz"
    folder = _unpack(out, ready / "product")
    listed = json.loads((folder / archive.LIST).read_text())
    psyche = json.loads((_unpack(base, ready / "psyche") / archive.LIST).read_text())
    assert (listed["name"], listed["version"], listed["psyche"]) == ("print-shop", "7.0", "1.2.3")
    assert listed["files"] == archive.entries(folder)
    assert listed["files"].items() >= psyche["files"].items()
    assert listed["files"].keys() - psyche["files"].keys() == {"print-shop", "shop/settings.json"}
    # Neither the scripts nor the archive know any product.
    for script in ("archive.py", "build_archive.sh", "test_archive.sh"):
        text = (REPO / "scripts/release" / script).read_text().lower()
        assert "lina" not in text.replace("'*lina*'", "").replace("'lina'", ""), script
    assert "lina" not in json.dumps({**psyche, "files": [f for f in psyche["files"] if "licenses/" not in f]}).lower()


@pytest.mark.parametrize("name", ["psyche", "Postgres", "README.txt", archive.LIST])
def test_a_product_cannot_replace_a_part_of_psyche(ready, name):
    base = _build(ready, "base")
    (ready / "parts").mkdir()
    (ready / "parts" / name).write_text("other")
    with pytest.raises(archive.Refused, match="already has"):
        archive.extend(base, "print-shop", "7.0", ready / "parts", ready / "out")
    assert not (ready / "out").exists()


def test_a_wrong_or_changed_input_leaves_no_archive(ready):
    with pytest.raises(archive.Refused, match="built for linux-arm64"):
        archive.build("macos-arm64", ready / "programs", ready / "postgres", ready / "notices", ready / "out")
    (ready / "postgres/lib/outside").symlink_to("/etc/hosts")
    with pytest.raises(archive.Refused, match="same folder"):
        _build(ready, "out")
    (ready / "postgres/lib/outside").unlink()
    (ready / "notices/CRATE-NOTICES.txt").write_text("")
    with pytest.raises(archive.subprocess.CalledProcessError):
        _build(ready, "out")
    assert not (ready / "out").exists()

    (ready / "notices/CRATE-NOTICES.txt").write_text("Rust dependencies\n")
    folder = _unpack(_build(ready, "base"), ready / "changed")
    (folder / "psyche-worker").write_text("changed")
    base = ready / "changed.tar.gz"
    with tarfile.open(base, "w:gz") as tar:
        tar.add(folder, folder.name)
    (ready / "parts").mkdir()
    (ready / "parts/shop").write_text("part")
    with pytest.raises(archive.Refused, match="own list"):
        archive.extend(base, "print-shop", "7.0", ready / "parts", ready / "out")


ROWS = [
    {"major": "18", "latestMinor": "8", "supported": True, "eolDate": "2030-11-14"},
    {"major": "19", "latestMinor": "2", "supported": True, "eolDate": "2031-11-13"},
    {"major": "9.6", "latestMinor": "24", "supported": False, "eolDate": "2021-11-11"},
]


def test_only_a_later_minor_version_of_the_same_major_version_counts():
    assert minor.newer("18.7", ROWS) == "18.8"
    assert minor.newer("18.8", ROWS) is None
    assert minor.newer("18.10", ROWS) is None
    assert minor.newer("18.7", [{**ROWS[0], "latestMinor": "10"}]) == "18.10"
    with pytest.raises(minor.Refused, match="no more security fixes"):
        minor.newer("18.7", [{**ROWS[0], "supported": False}])
    with pytest.raises(minor.Refused, match="0 rows"):
        minor.newer("18.7", ROWS[1:])


@pytest.fixture
def upstream(tmp_path, monkeypatch):
    """A copy of the server folder at 18.7 and a pretended release of 18.8."""
    root = tmp_path / "root"
    shutil.copytree(REPO / minor.SERVER, root / minor.SERVER)
    env = root / minor.SERVER / "versions.env"
    env.write_text(minor.re.sub(r"(?m)^PG_VERSION=.*$", "PG_VERSION=${PG_VERSION:-18.7}", env.read_text()))
    licence = (root / minor.SERVER / "licenses/PostgreSQL.txt").read_text()

    def release(text: str) -> str:
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as tar:
            entry = tarfile.TarInfo("postgresql-18.8/COPYRIGHT")
            entry.size = len(text.encode())
            tar.addfile(entry, io.BytesIO(text.encode()))
        source = bz2.compress(raw.getvalue())
        sha256 = hashlib.sha256(source).hexdigest()
        url = minor.SOURCE.format(version="18.8")
        answers = {minor.VERSIONS: json.dumps(ROWS).encode(), url: source,
                   url + ".sha256": f"{sha256}  postgresql-18.8.tar.bz2\n".encode()}
        monkeypatch.setattr(minor, "fetch", answers.__getitem__)
        return sha256

    return root, licence, release


def test_a_new_minor_version_is_found_and_applied_with_the_new_year(upstream):
    root, licence, release = upstream
    renewed = minor.re.sub(r"(Portions Copyright \(c\) \d{4})-\d{4}", r"\1-2099", licence)
    assert renewed != licence
    sha256 = release(renewed)
    assert minor.check(root) == {"version": "18.8", "sha256": sha256}
    minor.apply(root, "18.8", sha256)
    assert minor.shipped(root) == "18.8"
    env = (root / minor.SERVER / "versions.env").read_text()
    assert f"PG_SHA256=${{PG_SHA256:-{sha256}}}" in env and "PACKAGE_REVISION=${PACKAGE_REVISION:-1}" in env
    assert (root / minor.SERVER / "licenses/PostgreSQL.txt").read_text() == renewed
    assert minor.check(root) == {"version": "", "sha256": ""}


def test_a_changed_licence_or_source_or_major_version_needs_a_person(upstream):
    root, licence, release = upstream
    env = root / minor.SERVER / "versions.env"
    before = env.read_text()
    sha256 = release(licence.replace("without fee", "for a fee"))
    for _attempt in range(2):
        with pytest.raises(minor.Refused, match="review"):
            minor.apply(root, "18.8", sha256)
        assert (root / minor.SERVER / "licenses/PostgreSQL.txt").read_text() == licence
    for version, sum_, reason in [("18.8", "0" * 64, "mismatch"), ("19.2", sha256, "not a later minor"),
                                  ("18.7", sha256, "not a later minor"), ("18.8; id", sha256, "expected")]:
        with pytest.raises(minor.Refused, match=reason):
            minor.apply(root, version, sum_)
    assert env.read_text() == before


def test_a_new_minor_version_is_tested_everywhere_and_then_proposed_even_if_that_fails():
    watch, build = _workflow("postgres-minor"), _workflow("archive")
    assert watch["on"]["schedule"]
    jobs = watch["jobs"]
    assert jobs["test"]["uses"] == "./.github/workflows/archive.yml"
    assert jobs["test"]["with"].keys() == build["on"]["workflow_call"]["inputs"].keys()
    assert jobs["propose"]["needs"] == ["check", "test"] and "!cancelled()" in jobs["propose"]["if"]
    writers = [name for name, job in jobs.items() if "write" in job["permissions"].values()]
    assert writers == ["propose"]
    [job] = build["jobs"].values()
    assert [row["target"] for row in job["strategy"]["matrix"]["include"]] == list(archive.TARGETS)
    steps = "\n".join(step.get("run", "") for step in job["steps"])
    for part in ("server/build.sh", "server/test.sh", "build_archive.sh", "test_archive.sh", "tests/update.sh"):
        assert part in steps, part
    assert job["permissions"] == {"contents": "read"}
