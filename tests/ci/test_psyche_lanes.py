"""Tests for Psyche-native CI lane classification and irreversible-surface notices."""

from __future__ import annotations

import pytest

from scripts.ci import psyche_lanes


@pytest.mark.parametrize(
    ("paths", "expected_rust", "expected_postgres", "expected_toolbox", "expected_irreversible"),
    [
        (["README.md"], False, False, False, False),
        (["AGENTS.md", "docs/DESIGN-MAP.md"], False, False, False, False),
        ([".design-map/map.json", ".design-map/decisions.json", ".design-map/POLICY.md"], False, False, False, False),
        ([".agents/skills/store-migration/SKILL.md"], False, False, False, False),
        (["crates/method/AGENTS.md"], False, False, False, False),
        (["crates/permission/README.md"], True, True, False, True),
        (["crates/record/README.md"], True, True, False, False),
        (["crates/core/README.md"], True, True, False, False),
        (["docs/decisions/0038-licence-boundary.md"], False, False, False, True),
        (["scripts/ci/check_doc_paths.py", "tests/ci/test_psyche_lanes.py"], False, False, False, False),
        ([".github/psyche-crossings.txt"], False, False, False, False),
        (["crates/method/skills/browser-record/SKILL.md"], True, False, True, False),
        (["crates/method/skills/follow-playbook/scripts/watch-pr.ts"], False, False, True, False),
        (["crates/method/src/lib.rs"], True, False, True, False),
        (["crates/embed/src/lib.rs"], True, False, False, False),
        (["crates/behavior/src/lib.rs"], True, True, False, False),
        (["deny.toml"], True, False, False, False),
        (["crates/permission/src/lib.rs"], True, True, False, True),
        (["crates/contract/src/lib.rs"], True, False, False, True),
        (["contracts/product.schema.json"], True, False, False, True),
        (["crates/outlets/src/lib.rs"], True, True, False, True),
        (["crates/storage/postgres/migrations/0465_example.sql"], True, True, False, True),
        (["crates/seat-pg/src/lib.rs"], True, True, False, False),
        (["crates/recall-pg/src/lib.rs"], True, True, False, False),
        (["crates/cognition/src/moirai/mod.rs"], True, True, False, False),
        (["crates/core/Cargo.toml"], True, True, False, False),
        (["tests/seat-kit/tests/postgres.rs"], True, True, False, False),
        (["Cargo.toml"], True, True, False, False),
        (["Cargo.lock"], True, True, False, False),
        (["rust-toolchain.toml"], True, True, False, False),
        ([".github/workflows/ci.yml"], True, True, True, False),
        (["scripts/ci/psyche_lanes.py"], True, True, True, False),
    ],
)
def test_pull_request_classification(
    paths: list[str],
    expected_rust: bool,
    expected_postgres: bool,
    expected_toolbox: bool,
    expected_irreversible: bool,
) -> None:
    decision = psyche_lanes.classify(paths, event="pull_request")
    assert decision.rust is expected_rust
    assert decision.postgres is expected_postgres
    assert decision.toolbox is expected_toolbox
    assert decision.irreversible is expected_irreversible


def test_empty_pull_request_diff_fails_open() -> None:
    decision = psyche_lanes.classify([], event="pull_request")
    assert decision.rust is True
    assert decision.postgres is True
    assert decision.toolbox is True
    assert decision.irreversible is False
    assert "fail-open" in decision.reason


@pytest.mark.parametrize("event", ["push", "workflow_dispatch"])
def test_main_and_dispatch_always_run_all_lanes(event: str) -> None:
    decision = psyche_lanes.classify(["README.md"], event=event)
    assert decision.rust is True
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
        "postgres": "false",
        "toolbox": "false",
        "irreversible": "true",
    }

    summary = summary_file.read_text(encoding="utf-8")
    assert "Irreversible-surface paths changed (non-blocking notice)" in summary
    assert "`docs/decisions/0038-licence-boundary.md`" in summary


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
        "postgres": "true",
        "toolbox": "true",
        "irreversible": "false",
    }
