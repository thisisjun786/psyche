# What does not run yet

[CI](../../.github/workflows/ci.yml) runs every test in `tests/ci/`. Checks validates agent instructions, the workspace module graph and Python code with a pinned Ruff version. The Rust workspace checks formatting for all members and for loose test files in `apps/psyche-core/tests/`.

When a missing check starts running, update this page and its workflow in the same pull request.

## Jobs that are missing

| What | Why | When it comes back |
| --- | --- | --- |
| Live rollback rehearsal | [The protected trial](https://github.com/thisisjun786/psyche/actions/runs/51929272411) covered three checks. The current four-check recovery path runs against local merge histories and recorded Actions responses | Rehearse the four checks on a protected trial branch |
| Dependabot | No update configuration is installed. Rust workspace already checks dependency licenses with `cargo deny check` | Configure updates for Psyche's own manifests |

## Cradle

The `psyche-world` crate builds and its tests run in CI.

## Mnemosyne

The PostgreSQL job rehearses the store upgrade with `crates/storage/tests/upgrade.sh` and then runs the recovery suite in `crates/storage/tests/recovery.rs`, including local Git restoration. The separate links suite needs a disposable Neo4j Query API endpoint in addition to PostgreSQL.

The four server restart tests in `crates/seat-pg/tests/server.rs` need the private container and volume managed by `crates/seat-pg/tests/live.sh`. The CI job uses a shared PostgreSQL service and cannot kill it during other suites.

Two suites need the unpacked PostgreSQL archive from [the storage build](../../crates/storage/postgres/server/README.md), which no CI job builds. `crates/storage/tests/server.rs` starts, kills and stops the managed server. `apps/psyche-core/tests/update.sh` updates between two builds of Psyche with one migration between them, interrupts the update and the rollback at every step, and checks that forgotten data stays gone. The ignored test in `apps/psyche-core/tests/gateway_keys.rs` that opens a conversation on the managed database needs the same archive.

## Larnax

The workspace runs the method library, `crates/method/tests/layers.rs` and `crates/method/tests/shipped.rs`. No test here parses every field of a kit manifest or scenario ([#353](https://github.com/thisisjun786/psyche/issues/353)).

## Moirai

The offline model test in `crates/embed/tests/offline.rs` and the ignored test in `apps/psyche-core/tests/recall_models.rs` require both default models in `PSYCHE_EMBED_CACHE`. CI does not download them.

## RIYA

Two ignored tests write one entry to the login keychain of a Mac and remove it. CI has no macOS job. Linux runs the same conversation test with a script in place of `secret-tool`, not against a real Secret Service. On a Mac with an unlocked login keychain, run:

```sh
cargo test --locked -p psyche-model --lib keychain -- --include-ignored
cargo test --locked -p psyche-core --test keychain -- --include-ignored
```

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
