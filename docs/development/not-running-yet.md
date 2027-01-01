# What does not run yet

[CI](../../.github/workflows/ci.yml) runs every test in `tests/ci/`. Checks validates agent instructions, the workspace module graph and Python code with a pinned Ruff version. The Rust workspace checks formatting for all members and for loose test files in `apps/psyche-core/tests/`.

When a missing check starts running, update this page and its workflow in the same pull request.

## Jobs that are missing

| What | Why | When it comes back |
| --- | --- | --- |
| Live rollback rehearsal | [The protected trial](https://github.com/thisisjun786/psyche/actions/runs/51929272411) covered three checks. The current four-check recovery path runs against local merge histories and recorded Actions responses | Rehearse the four checks on a protected trial branch |
| Dependabot | No update configuration is installed. Rust workspace already checks dependency licenses with `cargo deny check` | Configure updates for Psyche's own manifests |

## Clotho

The `psys-world` crate builds and its tests run in CI.

## Mnemosyne

The PostgreSQL job rehearses the store upgrade with `crates/storage/tests/upgrade.sh` and then runs the recovery suite in `crates/storage/tests/recovery.rs`, including local Git restoration. It also checks that a missing graph preserves recall evidence and that a database outage mid-request stops the proposed action and reply. The separate links suite needs a disposable Neo4j Query API endpoint in addition to PostgreSQL.

The update job checks that the managed server stops even when another thread holds a lease. The four server restart tests in `crates/seat-pg/tests/server.rs` need the private container and volume managed by `crates/seat-pg/tests/live.sh`. The CI job uses a shared PostgreSQL service and cannot kill it during other suites.

The archive runs on macOS and ARM64 Linux only when [its workflow](../../.github/workflows/archive.yml) does: every week, and for a pull request that changes how it is built. No release publishes it yet.

The tests of large files with an S3-compatible store, in `crates/storage/tests/large_files.rs` and `apps/psyche-core/tests/git/large.rs`, use a mock bucket that checks no signature. Nothing in CI runs against a real S3 service.

## Themis

The workspace runs the method library, the tests of both packs, `crates/method/tests/layers.rs` and `crates/method/tests/shipped.rs`. No test here parses every field of a kit manifest or scenario ([#353](https://github.com/thisisjun786/psyche/issues/353)).

## Theia

CI has no macOS job, so it neither builds the Swift library in `crates/surface-desktop/macos/` nor operates a real window. Linux runs the same acts against a scripted app. On a Mac, allow Accessibility and Screen Recording to the program you start the tests from, and run:

```sh
swift test --package-path crates/surface-desktop/macos
cargo test --locked -p psys-surface-desktop -- --nocapture
```

Without Accessibility the second command says that no window was tried.

## Atropos

The offline model test in `crates/embed/tests/offline.rs` and the ignored test in `apps/psyche-core/tests/recall_models.rs` require both default models in `PSYCHE_EMBED_CACHE`. CI does not download them.

Another ignored test orders the same Korean and English memories with the [OMP Pass](../../apps/psyche-core/README.md#omp-pass), the local reranker and both, and prints how each did. It needs the default models and the earlier reranker in `PSYCHE_EMBED_CACHE`. Without a key it leaves the pass out. With one, it stops before its sends, retries included, pass a cap set by the number of questions. Set `PAIRED_QUESTIONS=5` for a trial first:

```sh
cargo test --locked -p psys --lib paired -- --ignored --nocapture
```

## Rhea

Two ignored tests write one entry to the login keychain of a Mac and remove it. CI has no macOS job. Linux runs the same conversation test with a script in place of `secret-tool`, not against a real Secret Service. On a Mac with an unlocked login keychain, run:

```sh
cargo test --locked -p psys-model --lib keychain -- --include-ignored
cargo test --locked -p psys --test keychain -- --include-ignored
```

Four ignored tests call real services and spend from an account. CI has no keys and runs the same paths against mock servers. Each test names the keys it needs and how many requests it sends:

```sh
cargo test --locked -p psys --test stencil the_real_pass -- --ignored --nocapture
cargo test --locked -p psys --test opengateway the_real_models -- --ignored --nocapture
cargo test --locked -p psys --test spotlight the_real_model -- --ignored --nocapture
cargo test --locked -p psys-tools --lib the_real_pass -- --ignored
```

## Checks that are missing

| Check | Why |
| --- | --- |
| `check_release_migrations.py` against a published release | No prior release tag exists. The script tests use a temporary tag with the current migration files and verify that changing a file fails. A release audit needs the actual previous tag in the checkout. |
| `check_changelog.py` | There is no changelog or fragment directory yet. Only the fixture tests have changes to validate. |
