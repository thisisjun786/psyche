# What does not run yet

Psyche came out of LINA's repository, and some checks and tests still need files that stayed there. `.github/workflows/ci.yml` runs only what runs today. This page names the rest. The Checks job runs the entire Python CI suite. Tests of legacy tools use isolated inputs where the original files are unavailable.

When something here runs again, take it off this page and out of the list in `ci.yml` in the same pull request.

## Jobs that are missing

| What | Why | When it comes back |
| --- | --- | --- |
| `core/` | It includes texts and data of LINA, so it is named under `exclude` in `Cargo.toml` | When these places are cut |
| Live rollback rehearsal | The source-pinned status trial passed. Running the whole repair, including the token merge and second dispatch, still needs a protected trial branch and Actions PR creation enabled | Verify on the trial branch before rollout |
| Dependabot (dependency rules now run via `cargo deny check` in `Rust workspace`) | Dependabot opens pull requests by itself and still names LINA's folders | With the revert |

## Cradle

The `psyche-world` crate builds and its tests run in CI. The older World simulation in `crates/world/` is not part of it: its modules still use the core's store and model client.
The excluded `core` package points to these sources and to the `world_runner` and `world_runner_live`
tests. CI builds neither that simulation nor those tests. The live test also needs `real-model`
and model credentials.

## Mnemosyne

`crates/storage/` holds the backup, restore, integrity and withdrawal code and its tests. The excluded core still owns the CLI and test harness. Its binary entry point is missing. The storage crate builds separately and does not include these files.

## Larnax

`crates/method/` holds method selection, assembly and pinning. The excluded core still supplies the build script and test harness. The parent `goals` module list is missing, so the three skill and private kit modules have no entry point. The reviewed library and the selection code now share this folder.

## Moirai

Database-backed interpretation and recall in `crates/cognition/src/memory/` and `crates/cognition/src/application/` still depend on the excluded core. The CI crate keeps its original module list. Until the core builds, `autotests = false` and `autobenches = false` keep `crates/cognition/tests/` and `crates/cognition/benches/` out of the cognition crate. The core manifest and harness own them. The history and person grounding tests still need the missing `confirmation.sql` fixture.

## Checks that are missing

| Check | Why |
| --- | --- |
| `check_agent_text.sh` | Some `AGENTS.md` files still name files that stayed in LINA |
| `check_module_graph.py` | LINA's module names are written into it |
| `check_rust_fmt.py` | It formats `core/tests/talk/`, where `reads.rs` names a module that stayed in LINA. `Rust` runs `cargo fmt` for the crates that build |
| `check_release_migrations.py` | Psyche has no release |
| `check_changelog.py` | There is no changelog, so it would pass on nothing |
| `ruff` | Needs a pinned download. It passes when run by hand |

## Skill tests that are left out

| Test | It reads |
| --- | --- |
| `crates/method/skills/container-image/scripts/check.test.mjs`: "the base slot image recipe holds the base contract" | LINA's slot image recipe |
| `crates/method/skills/report-document/scripts/check.test.mjs`: "the word list is the app's" | LINA's client word list |
