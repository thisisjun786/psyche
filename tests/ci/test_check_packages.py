# SPDX-License-Identifier: AGPL-3.0-only
"""Exercise the crates.io check against Cargo's own description of a small workspace."""

from pathlib import Path

import pytest

from scripts.ci import check_packages

ROOT = Path(__file__).resolve().parents[2]
PUBLIC = """version = "0.0.1-alpha.1"
edition = "2024"
license = "AGPL-3.0-only"
description = "A part"
repository = "https://example.com/parts"
homepage = "https://example.com"
readme = "README.md"
keywords = ["agent"]
categories = ["asynchronous"]
"""


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    (tmp_path / "LICENSE").write_text("AGPL")
    (tmp_path / "Cargo.toml").write_text('[workspace]\nmembers = ["base", "top", "mock"]\nresolver = "3"\n')
    for name, dependencies in {
        "base": '[dev-dependencies]\nmock = { path = "../mock" }\n',
        "top": '[dependencies]\nbase = { path = "../base", version = "=0.0.1-alpha.1" }\n',
        "mock": "",
    }.items():
        folder = tmp_path / name
        (folder / "src").mkdir(parents=True)
        (folder / "src/lib.rs").touch()
        (folder / "README.md").touch()
        (folder / "LICENSE").symlink_to("../LICENSE")
        private = "publish = false\n" if name == "mock" else ""
        (folder / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n{PUBLIC}{private}{dependencies}')
    return tmp_path


def errors(root: Path) -> list[str]:
    return check_packages.check(root, check_packages.workspace(root))


def test_the_repository_is_ready_and_ends_with_the_programs_people_install() -> None:
    packages = check_packages.workspace(ROOT)
    assert check_packages.check(ROOT, packages) == []
    ordered = check_packages.order(packages)
    assert set(ordered) == set(check_packages.published(packages))
    place = {name: at for at, name in enumerate(ordered)}
    assert place["psys-types"] < place["psys-outlets"] < place["psys-kit"]
    assert place["psys-kit"] < min(place["psyche-system"], place["psys"])


def test_a_package_follows_the_ones_it_needs(repo: Path) -> None:
    assert errors(repo) == []
    assert check_packages.order(check_packages.workspace(repo)) == ["base", "top"]


@pytest.mark.parametrize(("folder", "old", "new", "expected"), [
    ("base", 'description = "A part"\n', "", "base: add description"),
    ("base", '["agent"]', '["a-keyword-of-21-chars"]', "base: shorten the keyword"),
    ("base", '["agent"]', '["a", "b", "c", "d", "e", "f"]', "base: use at most five keywords"),
    ("base", 'license = "AGPL-3.0-only"', 'license = "MIT"', "base: declare AGPL-3.0-only, not MIT"),
    ("base", 'license = "AGPL-3.0-only"', 'license-file = "LICENSE"', "base: declare AGPL-3.0-only, not LICENSE"),
    ("base", 'mock = { path = "../mock" }', 'mock = { path = "../mock", version = "0.0.1-alpha.1" }',
     "base: name only the path of the development dependency mock"),
    ("base", "[dev-dependencies]", "[dependencies]", "base: depends on mock, which is not published"),
    ("top", '"=0.0.1-alpha.1"', '"0.0.1-alpha.1"', "top: ask for base =0.0.1-alpha.1"),
    ("mock", 'version = "0.0.1-alpha.1"', 'version = "0.0.2"', "use one version for the whole workspace"),
])
def test_what_crates_io_or_a_reader_would_miss_fails(repo: Path, folder: str, old: str, new: str, expected: str) -> None:
    manifest = repo / folder / "Cargo.toml"
    text = manifest.read_text()
    assert old in text
    manifest.write_text(text.replace(old, new))
    assert any(error.startswith(expected) for error in errors(repo)), errors(repo)


def test_the_archive_carries_the_licence_text(repo: Path) -> None:
    (repo / "top/LICENSE").unlink()
    assert errors(repo) == ["top: link LICENSE to the licence at the root"]
    (repo / "top/LICENSE").write_text("other terms")
    assert errors(repo) == ["top: LICENSE differs from the licence at the root"]


@pytest.mark.parametrize(("path", "entry"), [
    ("deny.toml", '    {{ crate = "{0}", allow = ["AGPL-3.0-only"] }},\n'),
    ("scripts/release/about.toml", '{0}.accepted = ["AGPL-3.0-only"]\n'),
])
def test_only_the_published_packages_may_use_the_agpl(tmp_path: Path, path: str, entry: str) -> None:
    packages = check_packages.workspace(ROOT)
    (tmp_path / "scripts/release").mkdir(parents=True)
    for name in ("deny.toml", "scripts/release/about.toml"):
        (tmp_path / name).write_text((ROOT / name).read_text())
    assert check_packages.check_lists(tmp_path, packages) == []
    text = (ROOT / path).read_text()
    kit = entry.format("psys-kit")
    assert kit in text
    for changed, wrong in {"": "psys-kit", kit + entry.format("stranger"): "stranger"}.items():
        (tmp_path / path).write_text(text.replace(kit, changed))
        assert check_packages.check_lists(tmp_path, packages) == [
            f"{path}: accept AGPL-3.0-only for exactly the published packages. Check {wrong}"]


@pytest.fixture
def wired(tmp_path: Path) -> Path:
    """An umbrella that uses `part`, which uses `helper`, beside the libraries that are unused on main."""
    crates = {"psyche-system": '[dependencies]\npart = { path = "../part" }\n',
              "part": '[dependencies]\nhelper = { path = "../helper" }\n', "helper": ""}
    crates |= dict.fromkeys(check_packages.UNUSED, "")
    (tmp_path / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\nresolver = "3"\n')
    for name, dependencies in crates.items():
        library(tmp_path, name, dependencies)
    return tmp_path


def library(root: Path, name: str, dependencies: str = "") -> None:
    (root / "crates" / name / "src").mkdir(parents=True)
    (root / "crates" / name / "src/lib.rs").touch()
    (root / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nedition = "2024"\n{dependencies}')


def unused(root: Path) -> list[str]:
    return [error.partition(":")[0] for error in check_packages.check_used(check_packages.workspace(root))]


def test_every_library_of_the_repository_is_used_or_listed() -> None:
    assert check_packages.check_used(check_packages.workspace(ROOT)) == []


def test_a_new_library_that_nothing_uses_fails(wired: Path) -> None:
    assert unused(wired) == []
    library(wired, "orphan")
    # Another unused library or a test does not make it used.
    library(wired, "user", '[dependencies]\norphan = { path = "../orphan" }\n')
    umbrella = wired / "crates/psyche-system/Cargo.toml"
    before = umbrella.read_text()
    umbrella.write_text(before + '[dev-dependencies]\norphan = { path = "../orphan" }\n')
    assert unused(wired) == ["orphan", "user"]
    umbrella.write_text(before + 'user = { path = "../user", optional = true }\n')
    assert unused(wired) == []


def test_a_program_needs_no_user(wired: Path) -> None:
    library(wired, "tool")
    (wired / "crates/tool/src/lib.rs").rename(wired / "crates/tool/src/main.rs")
    assert unused(wired) == []


def test_a_listed_library_leaves_the_list_once_it_is_used(wired: Path) -> None:
    with (wired / "crates/part/Cargo.toml").open("a") as manifest:
        manifest.write('psys-masking = { path = "../psys-masking" }\n')
    assert check_packages.check_used(check_packages.workspace(wired)) == [
        "psys-masking: remove it from UNUSED in scripts/ci/check_packages.py"]
