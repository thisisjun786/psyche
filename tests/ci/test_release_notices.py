"""Check the project licence and the notices each release must carry."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "ci"))

import check_packages
import check_ported_notices as cpn

HEAD = "| " + " | ".join(cpn.COLUMNS) + " |\n|" + " --- |" * len(cpn.COLUMNS) + "\n"
ROW = "| Vendor | `vendor/` | example.org | MIT | `vendor/LICENSE` | None | `psyche-server` | Keep. |\n"
OWN = "| Path | What |\n| --- | --- |\n| `LICENSE` | Own. |\n"
RELEASE = "LICENSE psyche-server psyche\nvendor/LICENSE psyche-server\n"
TERMS = (REPO / "LICENSE").read_bytes()
OURS = f"// SPDX-License-Identifier: {cpn.PROJECT}\n"
MIT = "// SPDX-License-Identifier: MIT\n"
SUL, LINA = (f"// SPDX-License-Identifier: LicenseRef-{name}\n" for name in ("Sustainable-Use-1.0", "LINA-Module-1.1"))


def _tree(root: Path, files: dict[str, str | bytes]) -> Path:
    base = {
        "LICENSE": TERMS,
        "vendor/LICENSE": "MIT\n",
        "vendor/code.rs": "// Vendored from example.org\n",
        "src/own.rs": OURS,
        "apps/psyche-core/src/lib.rs": OURS,
        cpn.TABLE: HEAD + ROW + "\n" + OWN,
        cpn.RELEASE_LIST: RELEASE,
    }
    for name, text in {**base, **files}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text if isinstance(text, bytes) else text.encode())
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for args in (["init", "-q"], ["add", "-A"]):
        subprocess.run(["git", *args], cwd=root, env=env, check=True, stdin=subprocess.DEVNULL, timeout=60)
    return root


def test_this_repository_has_a_row_and_a_notice_for_every_inherited_source():
    assert cpn.check(REPO) == []


def test_a_tree_whose_table_and_release_list_match_it_passes(tmp_path):
    assert cpn.check(_tree(tmp_path, {})) == []


def test_engine_tests_do_not_reuse_a_deleted_workspace(tmp_path, monkeypatch):
    root = _tree(tmp_path / "repo", {
        "Cargo.toml": '[workspace]\nmembers = ["crates/engine"]\n',
        "rust-toolchain.toml": (REPO / "rust-toolchain.toml").read_bytes(),
        "crates/engine/Cargo.toml": '[package]\nname = "engine"\nversion = "0.1.0"\nlicense = "AGPL-3.0-only"\n',
        "crates/engine/src/lib.rs": '''
#[test]
fn example_is_available() {
    assert!(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("example").exists());
}
''',
        "crates/engine/example": "A test fixture\n",
    })
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "shared-build"))
    assert cpn.check(root, test_engines=True) == []
    assert cpn.check(root, test_engines=True) == []


@pytest.mark.parametrize("source, passes", [
    ("", True),
    ('#[test]\nfn fails() { panic!("the second core is broken"); }\n', False),
    # The application is not on disk, so reaching for it cannot compile.
    ('const APP: &str = include_str!("../../../apps/psyche-core/src/lib.rs");\n', False),
])
def test_the_second_core_has_to_pass_without_the_application(tmp_path, source, passes):
    root = _tree(tmp_path / "repo", {
        "Cargo.toml": '[workspace]\nmembers = ["crates/second-core", "crates/other", "apps/core", "apps/core/evaluation"]\nresolver = "3"\n',
        "rust-toolchain.toml": (REPO / "rust-toolchain.toml").read_bytes(),
        "crates/second-core/Cargo.toml": '[package]\nname = "psys-second-core"\nversion = "0.1.0"\nlicense = "AGPL-3.0-only"\n',
        "crates/second-core/src/lib.rs": OURS + source,
        # Only --test-engines covers the rest of the workspace.
        "crates/other/Cargo.toml": '[package]\nname = "other"\nversion = "0.1.0"\nlicense = "AGPL-3.0-only"\n',
        "crates/other/src/lib.rs": OURS + "#[test]\nfn fails() { panic!(); }\n",
    })
    assert (cpn.check(root, test_second_core=True) == []) == passes


def test_a_missing_second_core_fails(tmp_path):
    root = _tree(tmp_path / "repo", {
        "Cargo.toml": '[workspace]\nmembers = ["crates/engine"]\n',
        "rust-toolchain.toml": (REPO / "rust-toolchain.toml").read_bytes(),
        "crates/engine/Cargo.toml": '[package]\nname = "engine"\nversion = "0.1.0"\nlicense = "AGPL-3.0-only"\n',
        "crates/engine/src/lib.rs": OURS,
    })
    assert cpn.check(root, test_second_core=True) == ["cargo check failed without Psyche Core"]


@pytest.fixture
def release(tmp_path):
    directory = tmp_path / "output"
    directory.mkdir()
    return directory


SERVER_NOTICES = ("LICENSE", "vendor/LICENSE", "LICENSES/extra.txt", "CRATE-NOTICES.txt")


@pytest.fixture
def server(tmp_path):
    root = _tree(tmp_path, {
        "LICENSES/extra.txt": "Dependency\n",
        cpn.RELEASE_LIST: RELEASE + "LICENSES/extra.txt psyche-server\n",
    })
    (root / "CRATE-NOTICES.txt").write_text("Rust dependencies\n")
    return root


@pytest.mark.parametrize("missing", SERVER_NOTICES)
def test_finished_archive_needs_every_notice_at_its_own_path(server, release, missing):
    name = "psyche-server-linux-arm64"
    with tarfile.open(release / f"{name}.tar.gz", "w:gz") as archive:
        for path in SERVER_NOTICES:
            folder = "elsewhere" if path == missing else "licenses"
            archive.add(server / path, f"{name}/{folder}/{path}")
    errors = cpn.check(server, release_dir=release)
    assert len(errors) == 1 and f"{name}/licenses/{missing}" in errors[0], errors


@pytest.mark.parametrize("source", ["changed", "link", "duplicate", "vendor"])
def test_server_requires_a_single_regular_copy_of_the_licence(server, release, source):
    name = "psyche-server-linux-x64"
    path = f"{name}/licenses/LICENSE"
    (server / "changed").write_bytes(TERMS.replace(b"2007", b"2008"))
    (server / "link").symlink_to("LICENSE")
    (server / "duplicate").write_bytes(TERMS)
    with tarfile.open(release / f"{name}.tar.gz", "w:gz") as archive:
        for notice in SERVER_NOTICES:
            if notice != "LICENSE":
                archive.add(server / notice, f"{name}/licenses/{notice}")
        if source == "duplicate":
            archive.add(server / "LICENSE", path)
        archive.add(server / source, path, recursive=False)
    errors = cpn.check(server, release_dir=release)
    assert len(errors) == 1 and path in errors[0], errors


@pytest.mark.parametrize("filename", [None, "other.tar.gz", "psyche-server.zip", "psyche-server.tar.gz"])
def test_empty_unrecognized_or_unreadable_release_fails(tmp_path, release, filename):
    root = _tree(tmp_path, {})
    if filename:
        (release / filename).write_bytes(b"broken")
    errors = cpn.check(root, release_dir=release)
    assert errors and str(release / (filename or "")) in errors[0], errors


def test_truncation_after_the_last_notice_still_fails(server, release):
    file = release / "psyche-server.tar.gz"
    with tarfile.open(file, "w:gz") as archive:
        for notice in SERVER_NOTICES:
            archive.add(server / notice, f"psyche-server/licenses/{notice}")
    assert cpn.check(server, release_dir=release) == []
    file.write_bytes(file.read_bytes()[:-8])
    errors = cpn.check(server, release_dir=release)
    assert errors and file.name in errors[0]


def test_release_only_outputs_the_complete_checked_batch(tmp_path):
    stage, output = tmp_path / "stage", tmp_path / "out"
    targets = ("psyche-server-linux-arm64", "psyche-server-linux-x64")
    for name in targets:
        folder = stage / name
        subprocess.run(["bash", REPO / "scripts/release/add_notices.sh", "psyche-server", folder], check=True)
        (folder / "licenses/CRATE-NOTICES.txt").write_text("Rust dependencies\n")

    notice = stage / targets[-1] / "licenses/LICENSES/Hermes-MIT.txt"
    original = notice.read_bytes()
    notice.unlink()
    pack = ["bash", REPO / "scripts/release/pack_archives.sh", stage, output]
    failed = subprocess.run(pack, capture_output=True, text=True)
    assert failed.returncode != 0 and not output.exists()
    assert targets[-1] in failed.stderr and notice.name in failed.stderr

    notice.write_bytes(original)
    subprocess.run(pack, check=True)
    assert sorted(p.name for p in output.iterdir()) == [f"{name}.tar.gz" for name in targets]
    with tarfile.open(output / f"{targets[-1]}.tar.gz") as packed:
        assert packed.extractfile(notice.relative_to(stage).as_posix()).read() == original


@pytest.mark.parametrize(
    ("files", "named"),
    [
        ({"other/LICENSE": "MIT\n"}, "other/LICENSE"),
        ({"other/UPSTREAM.md": "from elsewhere\n"}, "other/UPSTREAM.md"),
        ({"src/field.rs": "// Adapted from an example of another project\n"}, "src/field.rs:1"),
        ({"src/lib.rs": OURS.rstrip() + " AND Apache-2.0\n"}, "src/lib.rs:1"),
        ({"src/lib.rs": MIT}, "src/lib.rs:1"),
        ({"apps/psyche-core/LICENSE": TERMS}, "apps/psyche-core/LICENSE"),
        ({"LICENSES/Other-MIT.txt": "MIT\n"}, "LICENSES/Other-MIT.txt"),
    ],
)
def test_a_new_inherited_source_with_no_row_fails_by_its_path(tmp_path, files, named):
    errors = cpn.check(_tree(tmp_path, files))
    assert len(errors) == 1 and errors[0].startswith(named + ":"), errors


@pytest.mark.parametrize(
    ("row", "said"),
    [
        (ROW.replace("`vendor/LICENSE`", "in the files"), "names no notice file"),
        (ROW.replace("`vendor/LICENSE`", " "), "empty or missing cell"),
        (ROW.replace("`vendor/LICENSE`", "`vendor/NOTICE`"), "vendor/NOTICE, which does not exist"),
        (ROW.replace("`psyche-server`", "everywhere"), "ships in 'everywhere'"),
    ],
)
def test_a_row_with_no_notice_or_no_archive_fails(tmp_path, row, said):
    errors = cpn.check(_tree(tmp_path, {cpn.TABLE: HEAD + row + "\n" + OWN}))
    assert any(said in error for error in errors), errors


@pytest.mark.parametrize("path", ["vendor/LICENSE", "LICENSE"])
def test_a_required_notice_missing_from_the_server_release_fails(tmp_path, path):
    release = "".join(line for line in RELEASE.splitlines(keepends=True) if line.split()[0] != path)
    errors = cpn.check(_tree(tmp_path, {cpn.RELEASE_LIST: release}))
    archives = ["psyche-server"] if path == "vendor/LICENSE" else ["psyche", "psyche-server"]
    assert errors == [f"{cpn.RELEASE_LIST}: the archive {name} must carry {path} ({cpn.TABLE})" for name in archives]


def test_without_the_table_the_check_fails(tmp_path):
    _tree(tmp_path, {})
    (tmp_path / cpn.TABLE).unlink()
    assert cpn.check(tmp_path) == [f"{cpn.TABLE} is missing: it holds one row for each inherited source"]


def test_a_license_file_carried_by_release_list_for_package_deps_passes(tmp_path):
    files = {
        "LICENSES/Apache-2.0.txt": "Apache-2.0\n",
        cpn.RELEASE_LIST: RELEASE + "LICENSES/Apache-2.0.txt psyche-server\n",
    }
    assert cpn.check(_tree(tmp_path, files)) == []


@pytest.mark.parametrize("line", [
    "Ported from another project",
    "Copied from https://example.org/x",
    "Copyright (c) 2020 Someone",
    "Copyright 2020 Someone",
    "Copyright (c) Someone",
    "Copyright 2020 Someone, changed by LINA",
    "Licensed under the MIT License, changed for LINA",
    "Derived from someone/project (MIT)",
    "spdx-licence-identifier: Apache-2.0",
])
def test_unlisted_outside_source_in_engine_fails(tmp_path, line):
    path = "crates/cognition/recall.rs"
    errors = cpn.check(_tree(tmp_path, {path: OURS + f"// {line}\n"}))
    assert len(errors) == 1 and errors[0].startswith(f"{path}:2:"), errors


def test_linas_own_wording_in_an_engine_passes(tmp_path):
    own = ["The key is derived from sleep/activity signals.", "Copied from bonds/context so both agree.",
           "Copyright (c) 2026 LINA"]
    files = {"engine/recall.rs": OURS + "".join(f"// {line}\n" for line in own)}
    assert cpn.check(_tree(tmp_path, files)) == []


def test_an_unreadable_engine_source_fails(tmp_path):
    errors = cpn.check(_tree(tmp_path, {"engine/recall.rs": OURS.encode() + b"// Ported from \xff\n"}))
    assert len(errors) == 1 and errors[0].startswith("engine/recall.rs: "), errors


@pytest.mark.parametrize("path, declaration", [
    ("crates/model/src/lib.rs", SUL),
    ("engine/prompts/judge.md", LINA),
    ("vendor/copy.rs", LINA),
    ("vendor/mixed.rs", SUL.rstrip() + " AND Apache-2.0"),
    ("crates/model/src/lib.rs", MIT),
    ("apps/psyche-core/src/lib.rs", OURS + MIT),
    ("apps/psyche-core/src/lib.rs", SUL),
    ("apps/psyche-core/Cargo.toml", '[package]\nlicense = "MIT"\n'),
    ("engine/Cargo.toml", '[package]\nlicense-file = "../vendor/LICENSE"\n'),
    ("vendor/Cargo.toml", '[workspace.package]\nlicense = "MIT AND LicenseRef-Sustainable-Use-1.0"'),
    ("package.json", '{"license": "MIT"}'),
])
def test_another_licence_on_project_code_and_a_retired_one_anywhere_fail(tmp_path, path, declaration):
    errors = cpn.check(_tree(tmp_path, {path: declaration}))
    assert len(errors) == 1 and errors[0].startswith(path + ":"), errors


@pytest.mark.parametrize("declared", ["license.workspace = true", 'license = "AGPL-3.0-only"', 'license-file = "../../LICENSE"'])
def test_psyche_core_shares_the_root_licence(tmp_path, declared):
    assert cpn.check(_tree(tmp_path, {"apps/psyche-core/Cargo.toml": f"[package]\n{declared}\n"})) == []


def test_an_engine_package_has_to_declare_the_project_licence(tmp_path):
    root = _tree(tmp_path, {
        "Cargo.toml": '[workspace]\nmembers = ["crates/engine"]\n',
        "crates/engine/Cargo.toml": '[package]\nname = "engine"\nversion = "0.1.0"\n',
        "crates/engine/src/lib.rs": OURS,
    })
    assert cpn.check(root) == ["crates/engine/Cargo.toml: declare AGPL-3.0-only for engine"]


@pytest.mark.parametrize("text", [
    b"Scope note\n\n" + TERMS,
    TERMS.replace(b"free software", b"software", 1),
    TERMS.replace(b"\n", b"\r\n"),
    TERMS + b"\n",
    b"",
], ids=["a scope note", "a changed word", "other line ends", "an added line", "no text"])
def test_root_licence_requires_the_unchanged_text(tmp_path, text):
    assert text != TERMS
    errors = cpn.check(_tree(tmp_path, {"LICENSE": text}))
    assert len(errors) == 1 and errors[0].startswith("LICENSE: expected the unchanged AGPL-3.0"), errors


def test_missing_root_licence_fails(tmp_path):
    root = _tree(tmp_path, {})
    (root / "LICENSE").unlink()
    assert any(error.startswith("LICENSE is missing") for error in cpn.check(root))


def test_an_inherited_source_keeps_its_own_licence(tmp_path):
    assert cpn.check(_tree(tmp_path, {"vendor/mixed.rs": MIT.rstrip() + " AND Apache-2.0\n"})) == []


def test_third_party_dependencies_stay_permissive():
    policy = tomllib.loads((REPO / "deny.toml").read_text())["licenses"]
    copyleft = re.compile(r"GPL|SUL|SSPL|BUSL|MPL|EUPL|CC-BY-(?:NC|SA)")
    assert not [name for name in policy["allow"] if copyleft.search(name)]
    # Psyche's own published packages are the only exceptions, and only for the project licence.
    published = check_packages.published(check_packages.workspace(REPO))
    assert {name: package["source"] for name, package in published.items()} == dict.fromkeys(published)
    assert policy["exceptions"] == [{"crate": name, "allow": [cpn.PROJECT]} for name in sorted(published)]
