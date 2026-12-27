# Larnax (`psyche-method`)

Start with the [standalone library](README.md#standalone-library) for method selection, review and kit checks. The [Larnax guide](LIBRARY-GUIDE.md) covers authoring decisions for hosts.

## Where to look

| Task | Path |
| --- | --- |
| Change standalone selection, package indexing or kit checks | [Library](src/lib.rs), [packages](src/package.rs), [kits](src/kit.rs) |
| Change how a request is sorted | `crates/method/workflows/index.yaml`, then the part in `crates/method/workflows/how/` or `crates/method/workflows/what/` |
| Change what a kit needs or may do | `manifest.yaml` in the kit's folder ([format](kits/README.md)) |
| Add or change a scenario | `crates/method/scenarios/` ([format](scenarios/README.md)) |
| Record why an outside service is on or off | `crates/method/reviews/` ([format](reviews/README.md)) |
| Rules for a worker's subagents in the code kit | `crates/method/skills/follow-playbook/worker.md` |
| Rules for a report in Korean | `crates/method/skills/report-document/` |
| Inherited host asset readers | `crates/method/src/platform/assets/` |
| Inherited worker packaging | `crates/method/src/goals/kit/` |

## Inherited host conventions

The inherited readers and worker packaging are outside the standalone crate. Rebuild a host after editing embedded workflows, scenarios, manifests or skills. For skills loaded from disk, update the host's skill directory.

- Keep notes and scratch files out of `crates/method/skills/`.
- **A new skill** needs a case in `scripts/dev/skill_reach_cases.json`, with one request that should find it and one that should not. This also holds for a skill with `disable-model-invocation: true`.
- **`session-note`** is required for every skill without `disable-model-invocation: true`. It needs a Korean cue and at most 100 characters.
- **The code kit takes every skill** (`listed: all`), except the entry skills of other kits. If a new skill is not for workers, name it under `never` in `crates/method/kits/code/manifest.yaml`.
- **A new kit** also needs its manifest in `kits::bundled()` in `crates/method/src/platform/assets/kits.rs`. `crates/method/tests/kits.rs` compares that list with the folders.
- **Skill scripts** keep their test beside them as `<name>.test.mjs`, run by plain Node. `follow-playbook` (Bun) has a separate CI step.

## Anti-patterns

- **Adding a list item to a playbook part without checking `goal:`.** The front matter picks a goal's criteria by item number, counted from 1. An item added in the middle shifts them without an error (`crates/method/src/platform/assets/playbook.rs`).
- **Adding a `.test.ts` file to another skill.** `scripts/ci/check_library_tests.py` accepts it as a test, but no CI step runs it.
- **Shipping a script with no test.** The same check fails, unless the script is listed in its `UNTESTED` with a reason.
- **Changing a scenario without raising `version`, or deleting one without adding its ID to `retired.txt`.** `scripts/ci/check_scenarios.py` compares with the base commit.
- **Copying a coding skill to a second folder.** `scripts/ci/check_skill_homes.py` allows one home for each.
- **Linking from a skill to one its kit does not give.** `crates/method/tests/kits/refs.rs` fails on it, and on a link or principle name that leads nowhere.
- **Changing a shared skill for one kit only.** Every kit that lists it gets the change. Trace [affected kits and checks](kits/README.md#what-a-change-reaches).
- **Changing how `crates/method/skills/report-document/scripts/check.mjs` counts length without checking the examples.** Review [the length cases](skills/report-document/scripts/length-cases.json).
- **Putting an account, a real person's data or a secret in a kit or scenario.** Store owner data separately. The scenario loader refuses only the shapes it knows, so read the text too.

## Commands

From the repository root, run the standalone tests and asset checks. The [inherited kit tests](tests/kits.rs) require a separate application harness and are excluded by [Cargo.toml](Cargo.toml).

```sh
cargo test --locked -p psyche-method
python3 scripts/ci/check_library_tests.py
python3 scripts/ci/check_skill_homes.py
python3 scripts/dev/skill_reach.py --check-reach
git ls-files -z 'crates/method/skills/*/scripts/*.test.mjs' | xargs -0 node --test
```
