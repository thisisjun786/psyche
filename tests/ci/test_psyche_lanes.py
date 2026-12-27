"""Tests for Psyche-native CI lane classification and irreversible-surface notices."""

from __future__ import annotations

import io

import pytest

from scripts.ci import psyche_lanes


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
        (["crates/record/README.md"], True, False, False, False, False, False),
        (["apps/psyche-core/README.md"], True, False, False, False, False, False),
        (["crates/storage/README.md"], True, False, True, True, False, False),
        (["docs/decisions/0038-licence-boundary.md"], False, False, False, False, False, True),
        (["scripts/ci/check_doc_paths.py", "tests/ci/test_psyche_lanes.py"], False, False, False, False, False, False),
        ([".github/psyche-crossings.txt"], False, False, False, False, False, False),
        ([".github/workflows/verify-card.yml"], False, False, False, False, False, True),
        (["crates/method/skills/browser-record/SKILL.md"], True, False, False, False, True, False),
        (["crates/method/skills/follow-playbook/scripts/watch-pr.ts"], False, False, False, False, True, False),
        (["crates/method/src/lib.rs"], True, False, False, False, True, False),
        (["crates/embed/src/lib.rs"], True, False, False, False, False, False),
        (["crates/behavior/src/lib.rs"], True, False, False, False, False, False),
        (["crates/loop/src/lib.rs"], True, False, False, False, False, False),
        (["crates/world/src/life/mod.rs"], True, False, False, False, False, False),
        (["apps/psyche-core/Cargo.toml"], True, False, False, False, False, False),
        ([".config/nextest.toml"], True, False, False, False, False, False),
        (["deny.toml"], True, False, False, False, False, True),
        (["crates/permission/src/lib.rs"], True, False, False, False, False, True),
        (["crates/contract/src/lib.rs"], True, False, False, False, False, True),
        (["contracts/product.schema.json"], True, False, False, False, False, True),
        (["crates/outlets/src/lib.rs"], True, False, False, False, False, True),
        (["crates/storage/postgres/migrations/0465_example.sql"], True, False, True, True, False, True),
        (["crates/seat-pg/src/lib.rs"], True, False, True, True, False, False),
        (["crates/recall-pg/src/lib.rs"], True, False, True, True, False, False),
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
        lambda base, head: ["docs/decisions/0038-licence-boundary.md", "README.md"],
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
    assert "`docs/decisions/0038-licence-boundary.md`" in summary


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
        "toolbox": "true",
        "irreversible": "false",
    }
