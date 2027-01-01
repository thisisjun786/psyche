# Themis (`psys-method`)

Start with the [standalone library](README.md#standalone-library) for method selection, review and kit checks. The [Themis guide](LIBRARY-GUIDE.md) covers authoring decisions for hosts.

## Where to look

| Task | Path |
| --- | --- |
| Change standalone selection, package indexing or kit checks | [Library](src/lib.rs), [packages](src/package.rs), [kits](src/kit.rs) |
| Change how packs are chosen and joined | [Packs](src/pack.rs) |
| Change which skills a person can ask for by name | `src/lib.rs` of the [coding](../packs/psys-pack-coding/src/lib.rs) or [general](../packs/psys-pack-general/src/lib.rs) pack |
| Change how a person's own scenario is made, tried or turned on | [Scenario Studio](src/studio/mod.rs) |
| Change how a design map is checked, printed or edited | [Design map](src/design_map/mod.rs), then compare with [the recorded output](tests/design_map/record.mjs) |
| Change how a request is sorted | `crates/method/workflows/index.yaml`, then the part in `crates/method/workflows/how/` or `crates/method/workflows/what/` |
| Change what a kit needs or may do | `manifest.yaml` in the kit's folder ([format](KITS.md)) |
| Add or change a scenario | The pack of its subject, such as `crates/packs/psys-pack-general/scenarios/`, and the list in the `src/lib.rs` beside it ([format](SCENARIOS.md)) |
| Record why an outside service is on or off | `crates/packs/psys-pack-general/reviews/` ([format](../packs/psys-pack-general/reviews/README.md)) |
| Rules for a worker's subagents in the code kit | `crates/packs/psys-pack-coding/skills/follow-playbook/worker.md` |
| Rules for a report in Korean | `crates/packs/psys-pack-general/skills/report-document/` |

## Host conventions

The standalone crate does not load the whole catalog. A host brings its own reader. Rebuild a host after editing embedded workflows, scenarios, manifests or skills. For skills loaded from disk, update the host's skill directory.

- **The engine stays empty.** Put a skill, kit or scenario in the pack of its subject, never in `crates/method/`. A pack refers only to its own files and to `crates/method/workflows/`.
- Keep notes and scratch files out of `crates/packs/psys-pack-coding/skills/` and `crates/packs/psys-pack-general/skills/`.
- **A new skill** needs a case in `scripts/dev/skill_reach_cases.json`, with one request that should find it and one that should not. This also holds for a skill with `disable-model-invocation: true`.
- **`session-note`** is required for every skill without `disable-model-invocation: true`. It needs a Korean cue and at most 100 characters.
- **The code kit takes every skill** (`listed: all`), except the entry skills of other kits. If a new skill is not for workers, name it under `never` in `crates/packs/psys-pack-coding/kits/code/manifest.yaml`.
- **A new kit** needs every part listed in [the kit format](KITS.md). `crates/method/tests/shipped.rs` reads each folder.
- **Skill scripts** keep their test beside them as `<name>.test.mjs`, run by plain Node. `follow-playbook` (Bun) has a separate CI step.

## Anti-patterns

- **Adding a list item to a playbook part without checking `goal:`.** The front matter picks a goal's criteria by item number, counted from 1. An item added in the middle shifts them without an error.
- **Adding a `.test.ts` file to another skill.** `scripts/ci/check_library_tests.py` accepts it as a test, but no CI step runs it.
- **Shipping a script with no test.** The same check fails, unless the script is listed in its `UNTESTED` with a reason.
- **Changing a scenario without raising `version`, or deleting one without adding its ID to `retired.txt`.** `scripts/ci/check_scenarios.py` compares with the base commit.
- **Copying a coding skill to a second folder.** `scripts/ci/check_skill_homes.py` allows one home for each.
- **Linking from a skill to one its kit does not give.** `crates/method/tests/shipped.rs` fails on it, and on a link or principle name that leads nowhere.
- **Changing a shared skill for one kit only.** Every kit of the pack that lists it gets the change. Trace [affected kits and checks](KITS.md#what-a-change-reaches).
- **Changing how `crates/packs/psys-pack-general/skills/report-document/scripts/check.mjs` counts length without checking the examples.** Review [the length cases](../packs/psys-pack-general/skills/report-document/scripts/length-cases.json).
- **Putting an account, a real person's data or a secret in a kit or scenario.** Store owner data separately. Read the text of every kit and scenario for them.

## Commands

From the repository root, run the standalone tests and asset checks.

```sh
cargo test --locked -p psys-method -p psys-pack-coding -p psys-pack-general
python3 scripts/ci/check_library_tests.py
python3 scripts/ci/check_skill_homes.py
python3 scripts/dev/skill_reach.py --check-reach
git ls-files -z 'crates/packs/*/skills/*/scripts/*.test.mjs' | xargs -0 node --test
```
