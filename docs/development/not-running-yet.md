# What does not run yet

[CI](../../.github/workflows/ci.yml) runs every test in `tests/ci/`. Checks validates agent instructions, the workspace module graph and Python code with a pinned Ruff version. The Rust workspace checks formatting for all members and for loose test files in `apps/psyche-core/tests/`.

When a missing check starts running, update this page and its workflow in the same pull request.

## Jobs that are missing

| What | Why | When it comes back |
| --- | --- | --- |
| `core/` | It includes texts and data of LINA, so it is named under `exclude` in `Cargo.toml` | When these places are cut |
| Live rollback rehearsal | [The protected trial](https://github.com/thisisjun786/psyche/actions/runs/51929272411) covered three checks. The current four-check recovery path runs against local merge histories and recorded Actions responses | Rehearse the four checks on a protected trial branch |
| Dependabot | No update configuration is installed. Rust workspace already checks dependency licenses with `cargo deny check` | Configure updates for Psyche's own manifests |

## Cradle

The `psyche-world` crate builds and its tests run in CI. The older World simulation in `crates/world/` is not part of it: its modules still use the core's store and model client.
The excluded `core` package points to these sources and to the `world_runner` and `world_runner_live`
tests. CI builds neither that simulation nor those tests. The live test also needs `real-model`
and model credentials.

## Mnemosyne

The PostgreSQL job rehearses the store upgrade with `crates/storage/tests/upgrade.sh` and then runs the recovery suite in `crates/storage/tests/recovery.rs`, including local Git restoration. The separate links suite needs a disposable Neo4j Query API endpoint in addition to PostgreSQL. The older CLI and memory suite still depend on the excluded core.

The four server restart tests in `crates/seat-pg/tests/server.rs` need the private container and volume managed by `crates/seat-pg/tests/live.sh`. The CI job uses a shared PostgreSQL service and cannot kill it during other suites.

## Larnax

The workspace runs the method library and `crates/method/tests/layers.rs`. The legacy kit harness in `crates/method/tests/kits.rs` still imports the excluded core's kit and spending APIs.

## Moirai

Database-backed interpretation and recall in `crates/cognition/src/memory/` and `crates/cognition/src/application/` still depend on the excluded core. Until the core builds, `autotests = false` and `autobenches = false` keep `crates/cognition/tests/` and `crates/cognition/benches/` out of the cognition crate. The core manifest and harness own them. The history and person grounding tests still need the missing `confirmation.sql` fixture.

The offline model test in `crates/embed/tests/offline.rs` requires both default models in `PSYCHE_EMBED_CACHE`. CI does not download them.

## Checks that are missing

| Check | Why |
| --- | --- |
| `check_release_migrations.py` against a published release | No prior release tag exists. The script tests use a temporary tag with the current migration files and verify that changing a file fails. A release audit needs the actual previous tag in the checkout. |
| `check_changelog.py` | There is no changelog or fragment directory yet. Only the fixture tests have changes to validate. |

## Toolbox tests that are left out

Only these two tests need files from the original product. The rest of both files run.

| Test | It reads |
| --- | --- |
| `crates/method/skills/container-image/scripts/check.test.mjs`: "the base slot image recipe holds the base contract" | LINA's slot image recipe |
| `crates/method/skills/report-document/scripts/check.test.mjs`: "the word list is the app's" | LINA's client word list |
