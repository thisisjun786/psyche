"""Tests for Psyche-native CI lane classification and irreversible-surface notices."""

from __future__ import annotations

import io
import re
import shlex
import tomllib
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import check_packages, psyche_lanes


@pytest.mark.parametrize(
    (
        "paths",
        "rust_workspace",
        "rust_kits_icarus",
        "rust_kits_storage",
        "postgres",
        "toolbox",
        "irreversible",
    ),
    [
        (["README.md"], False, False, False, False, False, False),
        (["AGENTS.md", "docs/DESIGN-MAP.md"], False, False, False, False, False, False),
        ([".design-map/map.json", ".design-map/decisions.json"], False, False, False, False, False, False),
        ([".design-map/POLICY.md"], False, False, False, False, False, True),
        ([".agents/skills/store-migration/SKILL.md"], False, False, False, False, False, False),
        (["crates/method/AGENTS.md"], False, False, False, False, False, False),
        (["crates/permission/README.md"], True, False, False, False, False, True),
        (["crates/record/README.md"], True, False, False, True, False, False),
        (["apps/psyche-core/README.md"], True, False, False, False, False, False),
        (["apps/psyche-core/src/cli.rs"], True, False, False, False, False, False),
        (["crates/storage/README.md"], True, False, True, True, False, False),
        (["docs/decisions/0008-licence-boundary.md"], False, False, False, False, False, True),
        (["scripts/ci/check_doc_paths.py", "tests/ci/test_psyche_lanes.py"], False, False, False, False, False, False),
        ([".github/ci-stages.yml", ".github/psyche-crossings.txt"], False, False, False, False, False, False),
        ([".github/workflows/verify-card.yml"], False, False, False, False, False, True),
        (["crates/packs/psys-pack-general/skills/browser-record/SKILL.md"], True, False, False, False, True, False),
        (["crates/packs/psys-pack-coding/skills/follow-playbook/scripts/watch-pr.ts"], False, False, False, False, True, False),
        (["crates/method/src/lib.rs"], True, False, False, False, True, False),
        (["crates/embed/src/lib.rs"], True, False, False, False, False, False),
        (["crates/behavior/src/lib.rs"], True, False, False, False, False, False),
        (["crates/loop/src/lib.rs"], True, False, False, False, False, False),
        (["crates/world/src/life/mod.rs"], True, False, False, False, False, False),
        (["apps/psyche-core/Cargo.toml"], True, False, False, True, False, False),
        (["apps/psyche-core/src/bundle.rs"], True, False, False, True, False, False),
        (["apps/psyche-core/src/database.rs"], True, False, False, True, False, False),
        (["apps/psyche-core/src/release.rs"], True, False, False, True, False, False),
        (["apps/psyche-core/src/update.rs"], True, False, False, True, False, False),
        (["apps/psyche-core/tests/update.rs"], True, False, False, True, False, False),
        (["apps/psyche-core/tests/update.sh"], True, False, False, True, False, False),
        ([".config/nextest.toml"], True, False, False, False, False, False),
        (["deny.toml"], True, False, False, False, False, True),
        (["crates/permission/src/lib.rs"], True, False, False, False, False, True),
        (["crates/contract/src/lib.rs"], True, False, False, False, False, True),
        (["contracts/product.schema.json"], True, False, False, False, False, True),
        (["crates/outlets/src/lib.rs"], True, False, False, False, False, True),
        (["crates/storage/postgres/migrations/0465_example.sql"], True, False, True, True, False, True),
        (["crates/seat-pg/src/lib.rs"], True, False, True, True, False, False),
        (["crates/recall-pg/src/lib.rs"], True, False, True, True, False, False),
        (["crates/corpus-pg/src/lib.rs"], True, False, True, True, False, False),
        (["crates/corpus/src/journal.rs"], True, False, False, True, False, False),
        (["crates/session-journal-pg/src/lib.rs"], True, False, True, True, False, False),
        (["crates/ingest-pg/src/lib.rs"], True, False, False, True, False, False),
        (["crates/ingest/src/lib.rs"], True, False, False, True, False, False),
        (["crates/cognition/src/moirai/mod.rs"], True, False, False, True, False, False),
        (["crates/mind-cli/src/ledger.rs"], True, False, False, True, False, False),
        (["tests/icarus-replay/src/lib.rs"], False, True, False, False, False, False),
        (["tests/icarus-kit/Cargo.toml"], False, True, False, False, False, False),
        (["tests/seat-kit/tests/postgres.rs"], False, False, True, True, False, False),
        (["tests/moirai-kit/Cargo.toml"], False, False, True, False, False, False),
        (["tests/ledger-kit/Cargo.toml"], False, False, True, False, False, False),
        (["Cargo.toml"], True, True, True, True, False, False),
        (["Cargo.lock"], True, True, True, True, False, False),
        (["rust-toolchain.toml"], True, True, True, True, False, False),
        ([".github/workflows/ci.yml"], True, True, True, True, True, True),
        (["scripts/ci/psyche_lanes.py"], True, True, True, True, True, False),
    ],
)
def test_pull_request_classification(
    paths: list[str],
    rust_workspace: bool,
    rust_kits_icarus: bool,
    rust_kits_storage: bool,
    postgres: bool,
    toolbox: bool,
    irreversible: bool,
) -> None:
    decision = psyche_lanes.classify(paths, event="pull_request")
    assert decision.rust_workspace is rust_workspace
    assert decision.rust_kits_icarus is rust_kits_icarus
    assert decision.rust_kits_storage is rust_kits_storage
    assert decision.rust is (rust_workspace or rust_kits_icarus or rust_kits_storage)
    assert decision.postgres is postgres
    assert decision.toolbox is toolbox
    assert decision.irreversible is irreversible


def test_empty_pull_request_diff_fails_open() -> None:
    decision = psyche_lanes.classify([], event="pull_request")
    assert decision.rust is True
    assert decision.rust_workspace is True
    assert decision.rust_kits_icarus is True
    assert decision.rust_kits_storage is True
    assert decision.postgres is True
    assert decision.toolbox is True
    assert decision.irreversible is False
    assert "fail-open" in decision.reason


@pytest.mark.parametrize("event", ["push", "workflow_dispatch"])
def test_main_and_dispatch_always_run_all_lanes(event: str) -> None:
    decision = psyche_lanes.classify(["README.md"], event=event)
    assert decision.rust is True
    assert decision.rust_workspace is True
    assert decision.rust_kits_icarus is True
    assert decision.rust_kits_storage is True
    assert decision.postgres is True
    assert decision.toolbox is True


def test_cli_writes_github_output_and_irreversible_summary(tmp_path, monkeypatch) -> None:
    out_file = tmp_path / "output.txt"
    summary_file = tmp_path / "summary.md"
    monkeypatch.setenv("GITHUB_OUTPUT", str(out_file))
    monkeypatch.setenv("GITHUB_STEP_SUMMARY", str(summary_file))
    monkeypatch.setattr(
        psyche_lanes,
        "changed_files_from_git",
        lambda base, head: ["docs/decisions/0008-licence-boundary.md", "README.md"],
    )

    rc = psyche_lanes.main(["--event", "pull_request", "--base", "HEAD^1", "--head", "HEAD"])
    assert rc == 0

    outputs = dict(line.split("=", 1) for line in out_file.read_text(encoding="utf-8").splitlines())
    assert outputs == {
        "rust": "false",
        "rust_workspace": "false",
        "rust_kits_icarus": "false",
        "rust_kits_storage": "false",
        "postgres": "false",
        "postgres_update": "false",
        "toolbox": "false",
        "irreversible": "true",
    }

    summary = summary_file.read_text(encoding="utf-8")
    assert "| Rust workspace | `skip` |" in summary
    assert "| Rust kits (icarus) | `skip` |" in summary
    assert "| Rust kits (storage) | `skip` |" in summary
    assert "| PostgreSQL seat | `skip` |" in summary
    assert "| Toolbox | `skip` |" in summary
    assert "Irreversible-surface paths changed (non-blocking notice)" in summary
    assert "`docs/decisions/0008-licence-boundary.md`" in summary


def test_cli_stdin_mode_matches_scope_canary_contract(monkeypatch, capsys) -> None:
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)
    monkeypatch.setattr(psyche_lanes.sys, "stdin", io.StringIO("crates/behavior/src/lib.rs\n"))

    rc = psyche_lanes.main(["--event", "pull_request", "--stdin"])
    assert rc == 0

    outputs = dict(line.split("=", 1) for line in capsys.readouterr().out.splitlines())
    assert outputs == {
        "rust": "true",
        "rust_workspace": "true",
        "rust_kits_icarus": "false",
        "rust_kits_storage": "false",
        "postgres": "false",
        "postgres_update": "false",
        "toolbox": "false",
        "irreversible": "false",
    }


def test_cli_fails_open_when_git_diff_fails(tmp_path, monkeypatch) -> None:
    out_file = tmp_path / "output.txt"
    monkeypatch.setenv("GITHUB_OUTPUT", str(out_file))
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)
    monkeypatch.setattr(psyche_lanes, "changed_files_from_git", lambda base, head: None)

    rc = psyche_lanes.main(["--event", "pull_request"])
    assert rc == 0

    outputs = dict(line.split("=", 1) for line in out_file.read_text(encoding="utf-8").splitlines())
    assert outputs == {
        "rust": "true",
        "rust_workspace": "true",
        "rust_kits_icarus": "true",
        "rust_kits_storage": "true",
        "postgres": "true",
        "postgres_update": "true",
        "toolbox": "true",
        "irreversible": "false",
    }


def test_every_live_workspace_member_selects_its_direct_lanes():
    root = Path(__file__).resolve().parents[2]
    members = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["members"]
    storage = {"crates/storage", "crates/seat-pg", "crates/recall-pg", "crates/session-journal-pg", "crates/corpus-pg"}
    direct_db = storage | {"crates/corpus", "crates/capture", "crates/capture-pg", "crates/ingest", "crates/ingest-pg", "crates/cognition", "crates/mind-cli", "crates/fleet", "crates/fleet-pg", "crates/record", "apps/psyche-core"}
    for member in members:
        decision = psyche_lanes.classify([f"{member}/Cargo.toml"])
        assert decision.rust_workspace, member
        assert decision.rust_kits_storage == (member in storage), member
        assert not decision.rust_kits_icarus, member
        assert decision.postgres == (member in direct_db), member
        assert decision.toolbox == (member == "crates/method" or member.startswith("crates/packs/")), member


@pytest.mark.parametrize("path", [
    "apps/psyche-core/src/directory.rs",
    "apps/psyche-core/src/forget.rs",
    "apps/psyche-core/src/git.rs",
    "apps/psyche-core/src/git/command.rs",
    "apps/psyche-core/src/hygiene.rs",
    "apps/psyche-core/src/hygiene/tests/year.rs",
    "apps/psyche-core/src/recovery_sessions.rs",
    "apps/psyche-core/src/recovery_sessions/tests.rs",
    "apps/psyche-core/src/live.rs",
    "apps/psyche-core/src/live/open.rs",
    "apps/psyche-core/src/live/open/storage.rs",
    "apps/psyche-core/src/maintenance.rs",
    "apps/psyche-core/src/product.rs",
    "apps/psyche-core/src/service.rs",
    "apps/psyche-core/tests/maintenance.rs",
    "apps/psyche-core/src/seat/selection.rs",
    "apps/psyche-core/src/seat/selection/tests.rs",
    "apps/psyche-core/tests/support/postgres.rs",
    "apps/psyche-core/tests/gateway_keys.rs",
    "apps/psyche-core/src/originals/agent.rs",
    "apps/psyche-core/tests/originals.rs",
    "apps/psyche-core/tests/safety.rs",
    "apps/psyche-core/tests/safety/postgres.rs",
    "apps/psyche-core/tests/safety/conversation.rs",
])
def test_live_core_database_tests_select_postgres(path):
    assert psyche_lanes.classify([path]).postgres


@pytest.mark.parametrize("path", ["crates/storage/migrations/seat/001.sql", "crates/storage/migrations/recall/001.sql"])
def test_database_migrations_are_reported_and_tested(path):
    decision = psyche_lanes.classify([path])
    assert decision.irreversible_paths == (path,)
    assert decision.postgres and decision.rust_kits_storage and decision.rust_workspace


def test_verify_card_and_run_summary_flag_the_same_irreversible_paths():
    from subprocess import CompletedProcess

    from scripts.ci.verify_card import card

    files = [p + "file" if p.endswith("/") else p for p in psyche_lanes.IRREVERSIBLE_PREFIXES]
    for code in (0, 1):
        result = CompletedProcess([], code, stdout="[Test] OK · mechanisms 2 · pillars 1", stderr="bad proof")
        body = card("a" * 40, "https://example.org/run", files + ["ordinary"], result)
        assert body.startswith("<!-- design-map-verify-card -->")
        assert ("FAIL" in body) == ("bad proof" in body) == bool(code)
        assert ("PASS (2 mechanisms, 1 pillars)" in body) == (code == 0)
        assert "[Test]" not in body
        assert all(path in body for path in files)
        assert "ordinary" not in body


def test_postgres_targets_match_the_workspace_and_select_the_lane():
    root = Path(__file__).resolve().parents[2]
    jobs = YAML(typ="safe").load(root / ".github/workflows/ci.yml")["jobs"]
    packages = check_packages.workspace(root) + check_packages.workspace(root / "tests/seat-kit")
    targets = {
        pkg["name"]: {t["name"]: Path(t["src_path"]) for t in pkg["targets"] if "test" in t["kind"]}
        for pkg in packages
    }
    manifests = {Path(pkg["manifest_path"]): pkg["name"] for pkg in packages}
    selected = {}
    units = {}
    for lane in ("postgres-seat-run", "postgres-update-run"):
        for step in jobs[lane]["steps"]:
            for line in step.get("run", "").splitlines():
                if "cargo test" not in line:
                    continue
                args = shlex.split(line)
                if "--manifest-path" in args:
                    package = manifests[root / args[args.index("--manifest-path") + 1]]
                else:
                    package = args[args.index("-p") + 1]
                names = [args[i + 1] for i, flag in enumerate(args) if flag == "--test"]
                if "--lib" in args or "--bin" in args:
                    unit = "lib" if "--lib" in args else args[args.index("--bin") + 1]
                    units.setdefault((package, unit), []).append(args)
                    continue
                if not names:
                    names = targets[package]
                for name in names:
                    path = targets[package][name].relative_to(root).as_posix()
                    assert psyche_lanes.classify([path]).postgres, path
                    selected.setdefault((package, name), []).append(args)

    # The server crash suite needs a private container (crates/seat-pg/tests/live.sh).
    required = {
        (pkg["name"], target["name"])
        for pkg in packages for target in pkg["targets"]
        if "test" in target["kind"] and (
            pkg["name"].endswith("-pg") or {"postgres", "postgres-tests"}.intersection(target.get("required-features", []))
        )
    }
    required.discard(("psys-ledger-pg", "server"))
    assert required <= selected.keys(), sorted(required - selected.keys())

    # An exact filter can silently drop one case even when the target still runs.
    postgres_test = re.compile(r"#\[ignore.*PostgreSQL.*\]\s+(?:async )?fn (\w+)")
    for name, path in targets["psys"].items():
        for case in postgres_test.findall(path.read_text()):
            assert any(_runs_case(args, case) for args in selected.get(("psys", name), [])), (name, case)

    for package, unit, src in (
        ("psys", "lib", root / "apps/psyche-core/src"),
        ("psys-mind-cli", "psyche-mind", root / "crates/mind-cli/src"),
    ):
        for path in src.rglob("*.rs"):
            for case in postgres_test.findall(path.read_text()):
                modules = path.relative_to(src).with_suffix("").parts
                # Inline test modules and tests.rs share the same Rust name.
                if "tests" not in modules:
                    modules = (*modules, "tests")
                full_name = "::".join((*modules, case))
                assert any(_runs_case(args, full_name) for args in units.get((package, unit), [])), full_name


def _runs_case(args, case):
    if "--ignored" not in args and "--include-ignored" not in args:
        return False
    # CI names the target last, then supplies filters on either side of `--`.
    for flag, width in (("--lib", 1), ("--bin", 2), ("--test", 2)):
        if flag in args:
            tail = args[args.index(flag) + width:]
            break
    else:
        tail = args[args.index("--") + 1:]

    def matches(pattern):
        return case == pattern if "--exact" in args else pattern in case

    filters = []
    tokens = iter(tail)
    for arg in tokens:
        if arg == "--skip":
            if matches(next(tokens)):
                return False
        elif not arg.startswith("-"):
            filters.append(arg)
    return not filters or any(matches(part) for part in filters)


@pytest.mark.parametrize("target", ["--lib", "--bin psyche-mind", "--test git"])
def test_ignored_case_must_match_the_command_filter(target):
    assert _runs_case(shlex.split(f"{target} replay -- --ignored"), "tests::replay")
    assert not _runs_case(shlex.split(f"{target} unrelated -- --ignored"), "tests::replay")
    assert not _runs_case(shlex.split(f"{target} -- --ignored --skip replay"), "tests::replay")
    assert not _runs_case(shlex.split(f"{target} replay -- --exact --ignored"), "tests::replay")


def test_direct_database_sources_and_fixtures_select_postgres():
    root = Path(__file__).resolve().parents[2]
    core = root / "apps/psyche-core"
    direct = re.compile(r"\b(?:psys_\w+_pg|tokio_postgres|deadpool_postgres)::|#\[ignore.*PostgreSQL")
    missing = []
    for folder in (core / "src", core / "tests"):
        for source in folder.rglob("*.rs"):
            if direct.search(source.read_text()):
                path = source.relative_to(root).as_posix()
                if not psyche_lanes.classify([path]).postgres:
                    missing.append(path)
    assert not missing, sorted(missing)


def test_only_isolated_seat_tests_can_drop_the_update_from_a_postgres_run():
    from itertools import product

    extra = ["README.md", ".design-map/map.json", "apps/psyche-core/tests/update.rs",
             "apps/psyche-core/tests/gateway_keys.rs", "crates/storage/migrations/seat/001.sql",
             "scripts/release/archive.py", "Cargo.toml", "unknown.rs"]
    for prefix, path in product(psyche_lanes.SEAT_ONLY_TESTS, extra):
        seat = prefix + "example.rs" if prefix.endswith("/") else prefix
        expected = path not in {"README.md", ".design-map/map.json"}
        for paths in ([seat, path], [path, seat, path]):
            decision = psyche_lanes.classify(paths)
            assert decision.postgres and decision.postgres_update == expected, paths
            assert psyche_lanes.classify(paths, event="push").postgres_update
