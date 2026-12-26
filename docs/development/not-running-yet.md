# What does not run yet

Psyche came out of LINA's repository, and some checks and tests still need files that stayed there. `.github/workflows/ci.yml` runs only what runs today. This page names the rest. No test was deleted or changed for this. What cannot run is left out of its job by name.

When something here runs again, take it off this page and out of the list in `ci.yml` in the same pull request.

## Jobs that are missing

| What | Why | When it comes back |
| --- | --- | --- |
| Runtime types, build and tests (`agent-runtime`) | It builds and its tests run by hand. The job is not written yet | With #38 |
| Format, Clippy and tests of the runtime's Rust | Belong to the same repair. The tests have never run in any CI | With the runtime |
| `core/` | It includes texts and data of LINA, so it is named under `exclude` in `Cargo.toml` | When these places are cut |
| Taking a bad merge back by itself (`auto-revert.yml`) | Needs its App and a full run to look at | Before the first normal pull request |
| Dependency rules (`cargo-deny.yml`) and Dependabot | They open issues and pull requests by themselves, and name LINA's folders | With the revert. **Until then nothing checks new dependencies** |
| macOS and Linux arm64 | No job builds the runtime there | After the runtime |

## Cradle

`world-engine/` holds the World simulation. Its modules still use the core's store and model client.
The excluded `core` package points to these sources and to the `world_runner` and `world_runner_live`
tests. CI builds neither the simulation nor those tests. The live test also needs `real-model`
and model credentials. No standalone Cradle package exists yet.

## Mnemosyne

`storage-engine/` holds the backup, restore, integrity and withdrawal code and its tests. The excluded core still owns the CLI and test harness. Its binary entry point is missing. The storage crate builds separately and does not include these files.

## Larnax

`method-engine/` holds method selection, assembly and pinning. The excluded core still supplies the build script and test harness. The parent `goals` module list is missing, so the three skill and private kit modules have no entry point. The reviewed library and the selection code now share this folder.

## Checks that are missing

| Check | Why |
| --- | --- |
| `check_agent_text.sh` | Some `AGENTS.md` files still name files that stayed in LINA |
| `check_module_graph.py` | LINA's module names are written into it |
| `check_rust_fmt.py` | It formats `core/tests/talk/`, where `reads.rs` names a module that stayed in LINA. `Rust` runs `cargo fmt` for the crates that build |
| `check_release_migrations.py` | Psyche has no release |
| `check_changelog.py` | There is no changelog, so it would pass on nothing |
| `ruff` | Needs a pinned download. It passes when run by hand |

## Test files that are left out

| File | On the day of the move | It reads |
| --- | --- | --- |
| `tests/ci/test_auto_revert.py` | 26 of 47 fail | `auto-revert.yml` and `nightly-ci.yml`. It comes back with the revert |
| `tests/ci/test_ci_stages.py` | 9 of 10 fail | LINA's `ci.yml` |
| `tests/ci/test_codex_review_gate.py` | 7 of 137 fail | `codex-review-gate.yml` |

## Single tests that are left out

The other tests of these files run.

| Test | It reads |
| --- | --- |
| `tests/ci/test_cargo_test_parallel.py::test_engine_jobs_cover_full_targets_and_feature_gated_cases` | the engine jobs of LINA's `ci.yml` |
| `tests/ci/test_cargo_test_parallel.py::test_the_macos_archive_holds_the_whole_workspace` | the macOS job of LINA's `ci.yml` |
| `tests/ci/test_check_anti_slop.py::test_regex_with_backtick_in_real_product_file_does_not_hide_later_code` | `apps/web/src/markdown.tsx` |
| `tests/ci/test_check_module_graph.py::test_real_repository_checkout_passes` | the folders `apps` and `services` |
| `tests/ci/test_check_release_migrations.py::test_real_repository_checkout_passes` | a release tag. Psyche has no release |
| `tests/ci/test_check_rust_fmt.py::CheckRustFmtTest::test_ci_format_command_rejects_unformatted_talk_files` | the format step of LINA's `ci.yml` |
| `method-engine/skills/container-image/scripts/check.test.mjs`: "the base slot image recipe holds the base contract" | `deploy/slot/Dockerfile` |
| `method-engine/skills/report-document/scripts/check.test.mjs`: "the word list is the app's" | `apps/client/src/words.ts` |
