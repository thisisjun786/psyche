# CI

`.github/workflows/ci.yml` runs on every pull request to `main` and every push there. What it leaves out, and why, is in [not-running-yet.md](not-running-yet.md).

| Job | What it does |
| --- | --- |
| **Checks** | The scripts in `scripts/ci/` that can run here, and their tests |
| **Rust** | Format, Clippy and tests for the root workspace and `tests/icarus-replay/`. `Rust umbrella` boots a core without optional parts and builds [each assembly alone](#the-features-of-the-umbrella) |
| **PostgreSQL seat** | Storage and recall checks, including conversation order after the memory CLI withdraws a line and restarts. A second job builds the PostgreSQL that Psyche ships and [updates between two versions](#updates-and-archives) |
| **Toolbox** | Tests of the skills |

Every push has its own run. A newer commit to a pull request replaces its previous run.

## Design map

Run `bash scripts/ci/check_design_map.sh` from the workspace root to repeat
the Checks job. It uses Cargo and the locked `psyche-design-map` binary to
validate the map and its evidence, then render and verify a temporary summary.
Use `--root DIR` or `--repo DIR` to check another checkout. Fix errors in
`.design-map/` and leave `docs/DESIGN-MAP.md` out of feature PRs.

Verify Card runs the same native check and reports the paths flagged by
Changes. A separate job updates the PR comment without checking out PR code.
Review Gate, workflow lint and Scope Canary also run from this repository.

To decline a P2 or P3 review finding, a maintainer replies `Declined: <reason>`
and resolves the thread. Then rerun the failed Review Gate job. It passes
without a new commit. An open thread, a P0 or P1 finding and a finding written
in the review body still block.

Scope Canary replays the PR classifier on each first-parent diff after a
failure on `main` and reports missed lanes on the affected PRs.

After a merge, [Sync design map summary](../../.github/workflows/sync-design-map-doc.yml)
runs the same script with `--write-doc` to regenerate and verify
`docs/DESIGN-MAP.md` in the latest `main` checkout. It updates one summary-only
PR and enables auto-merge under the usual checks and review.

## Updates and archives

`PostgreSQL update run` builds the shipped PostgreSQL from source, or takes it
from the cache while its folder is unchanged. It then runs
`apps/psyche-core/tests/update.sh`, which builds this version and a later one
with one more migration, updates between them and goes back. Both directions are
interrupted at every step, for single programs and for whole archives.

[Psyche archive](../../.github/workflows/archive.yml) builds the
[complete archive](../../scripts/release/README.md) on Linux x86-64, Linux ARM64
and macOS, starts it with nothing else installed and repeats the update tests.
It runs weekly, by hand and for pull requests that change `scripts/release/` or
the PostgreSQL build. The archives stay with the run for 14 days.

[PostgreSQL security updates](../../.github/workflows/postgres-minor.yml) asks
postgresql.org every day for a newer minor version. It runs the archive workflow
with it and opens a pull request that names the result.
`scripts/ci/postgres_minor.py` finds and applies the version. The run turns red
when PostgreSQL ends support for the major version. A branch
`automation/postgres-<version>` means that the version was proposed. Delete the
branch to have it proposed again.

## Icarus replay and loop exploration

`tests/icarus-replay/` has its own Cargo workspace and lockfile. To repeat
the Rust job's replay checks from the repository root, run

```sh
cargo fmt --manifest-path tests/icarus-replay/Cargo.toml -- --check
cargo clippy --manifest-path tests/icarus-replay/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path tests/icarus-replay/Cargo.toml --locked
```

The root workspace tests run the bounded loop search. At 03:17 UTC each
day, `.github/workflows/loop-explorer.yml` runs the normally ignored
`full_search` test on the default branch. This separate workflow logs state
counts for all six cases and stays outside the automatic repair process.
To repeat it locally, run

```sh
cargo test --locked --release -p psys-loop --test explore -- --ignored --exact full_search --nocapture
```

## When main fails

Require merge commits, resolved conversations and the three checks above from GitHub Actions, with no bypass. Enable **Allow GitHub Actions to create and approve pull requests**. The device creates PRs and never approves them.

`Checks` uses the newest completed result on `main`. A running push leaves the previous result in effect, and so does a first failure while the device is still working on it. If the device has stopped or never started without a retry, the first failure counts. A failed retry or cancellation blocks ordinary PRs. A verified full Actions bot dispatch on a newer commit can supply the result after a token merge. Probes never count. If GitHub cannot provide a result, the gate stops.

An ordinary PR can finish its checks once even if `main` advances or its branch falls behind. A PR that passed before `main` turned red can still merge. The device investigates from the newest tip of `main`. An investigation stops if the branch has moved, and the new push gets its own run.

For a manual repair, a maintainer first reviews a same-repository PR based on the current tip and then applies `main-red-fix`. Create that label before rollout. Only the labeling event by a user with write access or higher authorizes the exception. Reapply after any change. All three jobs still have to pass. Repair a migration with a new migration.

GitHub loads `auto-revert.yml` itself from the current default branch. A merge that changes the workflow can still disable or alter the repair. Review workflow edits separately. A read-only job selects the most recent successful push before the failed run, looking back at most ten pages of 100 successful pushes. All four jobs with write access check out that same SHA. Before importing any repository code, the investigation verifies that the checkout precedes the failure on the first-parent chain. The full history supplies Git objects for inspection only. If selection or verification fails, or the earlier checkout predates the device, inspect the failed run manually.

If any of these jobs fails or is cancelled, `report` says so in an issue. It uses nothing from the repository, so it also works when a merge broke the device itself. It cannot help when a merge broke `auto-revert.yml`.

The device opens an issue and retries failed jobs once. A successful retry is recorded as likely flaky. After a repeated failure, read-only jobs check the last green commit, every subsequent merge and the suspect change in isolation. The suspect merge must fail again. Unknown diagnostics, joint failures, dependent changes, migrations, workflow edits and conflicts require human intervention.

The device opens a draft that restores only the affected files. It dispatches full CI on the draft head. Only the `mirror` job can post the three commit statuses, after checking the run, job outcomes, repository, PR and both live refs. It marks a green draft ready and requests a normal merge at the verified head. A second full dispatch checks the resulting `main` commit before the issue closes. If any step fails, inspect the issue and run before intervening.

What the device has not shown yet: a first failure on `main` itself, where GitHub wakes it through `workflow_run` (seen only for a green run, which it skips), two merges that fail together, and a merge with a migration. The cases it has shown ran on a protected branch: #155 was taken back by #157, and #158, which failed once, stayed. Watch the first real failure on `main`.

For a future review gate, require the same repository, PR author `github-actions[bot]` (ID `41898282`), head `revert/<culprit SHA>-<base SHA>`, matching parent and the verified device run for that exact head. A branch name or commit author alone is insufficient.

## The crates

`Cargo.toml` names the crates that build alone.

Run `python3 scripts/ci/check_icarus_layers.py` from the root to check the
dependencies of every workspace package. `ALLOWED` in the script is the full
list. A package that is not in it fails the check, even without dependencies,
so add a new one together with the packages it may use. `Checks` uses
`cargo metadata --format-version 1 --no-deps --offline`
to read declarations without fetching or building dependencies.

The same check reads independent Cargo workspaces, including replay.
No engine may depend on `apps/psyche-core/`, including through build, development or
target-specific dependencies. The showroom can depend on the engines it assembles.

| Package | Allowed direct workspace dependencies |
| --- | --- |
| `psys-types`, `psys-masking`, `psys-contract`, `psys-fleet`, `psys-git-sync`, `psys-mock-gateway` | None |
| `psys-storage` | `psys-contract` |
| `psys-surface` | `psys-outlets` |
| `psys-surface-browser` | `psys-outlets`, `psys-surface` |
| `psys-loop`, `psys-outlets` | `psys-types` |
| `psys-pack-coding`, `psys-pack-general` | `psys-method` |
| `psys-permission`, `psys-model`, `psys-behavior`, `psys-cognition`, `psys-world`, `psys-harness`, `psys-method`, `psys-corpus` | `psys-types`, `psys-outlets` |
| `psys-session-journal` | Also `psys-permission`, `psys-masking` |
| `psys-runtime` | The contracts, `psys-loop`, `psys-permission`, `psys-session-journal` |
| `psys-tools` | The contracts, `psys-contract` and `psys-session-journal` |
| `psys-ledger-pg` | The contracts, `psys-storage`. Its tests also use `psys-backend` |
| `psys-fleet-pg` | `psys-fleet` and `psys-storage` |
| `psys-corpus-pg` | The contracts, `psys-corpus` and `psys-storage` |
| `psys-session-journal-pg` | The contracts, `psys-session-journal` and `psys-storage`. Its tests also use `psys-permission` |
| `psys-embed` | `psys-outlets` |
| `psys-connector-runner` | None |
| `psys-ingest` | `psys-connector-runner` |
| `psys-capture` | `psys-types`, `psys-outlets`, `psys-connector-runner` |
| `psys-ingest-pg` | `psys-ingest`, `psys-storage`. Its tests also use `psys-connector-runner` |
| `psys-recall-pg` | `psys-outlets`, `psys-cognition` and `psys-storage` |
| `psys-capture-pg` | The contracts, `psys-capture` and `psys-storage`. Its tests also use `psys-connector-runner` |
| `psys-model-relay` | The contracts and `psys-model` |
| `psys-kit` | The contracts, `psys-contract`, `psys-permission`, `psys-session-journal`, `psys-runtime` and, as an option, `psys-tools`. Its tests also use `psys-world` |
| `psys-channel` | `psys-outlets` |
| `psys-channel-telegram`, `psys-channel-mail` | `psys-outlets` and `psys-channel`. Their tests also use `psys-backend` and `psys-types` |
| `psys-backend` | The contracts, `psys-permission` and, as an option, `psys-channel` |
| `psys-second-core` | The contracts, `psys-session-journal`, `psys-runtime`, `psys-harness`, `psys-kit` and `psys-backend`. Its tests also use `psys-fleet`, `psys-contract`, `psys-storage`, `psys-method`, the packs and `psys-git-sync` |
| `psys`, `psys-mind-cli` | The packages they assemble |
| `psyche-system` | The contracts, `psys-permission`, `psys-session-journal`, `psys-runtime`, `psys-kit` and `psys-backend`, and every other library package as an option. It only re-exports them. Its tests also use `psys-mock-gateway` |

Every package has one place in the script: a module in `MODULES`, a PostgreSQL adapter in
`ADAPTERS`, the Core Slot in `CORE_SLOT` or an application. The check also judges these
lists, so no entry in `ALLOWED` or `DEV_ONLY` can

- join two modules. Only Tethys and Theia share `psys-connector-runner`.
- let an adapter use more than the module it serves, storage and the contracts.
- turn the kernel around. Use goes one way: the contracts, `psys-permission`, Icarus, `psys-kit`.
- give `psys-kit` or `psys-second-core` any module but Icarus and Daedalus.

`psys-kit` may use `psys-tools`, and `psys-backend` may use `psys-channel`, only as an optional
dependency. `psys-types` and `psys-loop` take no external libraries.

These rules include optional, target-specific, build and dev dependencies.
Local paths must lead to the listed workspace packages, even under an alias.
Remove forbidden declarations and break any reachable workspace dependency
cycle. Run `python3 -m pytest tests/ci/test_check_icarus_layers.py` to test
the check against temporary Cargo workspaces.

## The features of the umbrella

`python3 scripts/ci/check_umbrella.py` reads the features of `psyche-system` and asks
`cargo tree` what each one links. Without features that is the Core Slot and Icarus and
nothing else. Every other package has to be optional behind the feature of its role, and
`full` and `pg` have to name all of theirs. Add a new library package to the umbrella with
its feature, and a new module to `MODULES` in the script.

With `--build` it also type-checks no features, `tools`, `pg`, `surface-browser`, each
pack, `full`, and the system without each module in turn. Cargo resolves each of them
alone, so a part that compiles only beside another one fails here. The job `Rust umbrella`
runs this and the tests of `psyche-system`, `psys-second-core`, `psys-kit` and `psys-backend`
without features.

## Views of the agent engines

Run `python3 scripts/ci/check_projections.py` from the root. It fails when SQL of
one agent engine names the schema of another, such as `psyche_clotho` in the
recall store. `OWNERS` in the script says which files belong to which engine.
The seat migrations may name no view, and in shared code one SQL text may not name
two. The check also compares its list with `PROJECTIONS` in
`crates/storage/src/schema.rs`, so register a new view in both. It reads string
literals and SQL files, and skips comments, tests and examples. To fix a finding,
pass the result through the ledger or a typed contract. Run
`python3 -m pytest tests/ci/test_check_projections.py` to test the check.

## Published packages

`python3 scripts/ci/check_packages.py` reads the same Cargo declarations. Every package that
is not marked `publish = false` needs its crates.io fields, the licence text in its own folder
and the exact workspace version on each package it uses. A development dependency names only
its path, because Cargo then leaves it out of the archive. `deny.toml` and
`scripts/release/about.toml` must accept the AGPL for exactly these packages. `--order` prints the
[order of an upload](versioning.md#making-a-release).

## The second core

`python3 scripts/ci/check_ported_notices.py --test-second-core` copies the
crates to a temporary folder without `apps/` and runs the tests of
[`psys-second-core`](../../crates/second-core/README.md) there. The first shard of the
Rust workspace job runs it. A failure means that a product can no longer
replace Psyche Core. Move what it lacks into `crates/kit/`, and keep the second
core within 1,000 lines. `--test-engines` runs every crate the same way.

## Contributor signatures

[CLA](../../.github/workflows/cla.yml) checks that everyone who wrote a commit in a
pull request has signed [CLA.md](../../CLA.md). An unsigned author gets one
comment with the sentence to post. The repository owner and Dependabot need no signature.

Signatures live on the `cla-signatures` branch, in the file that `path-to-signatures` names. The
workflow needs that branch and file to exist, and cannot write to a protected
branch. If the CLA changes in a way that needs new signatures, add a file for the
next version there, starting from `{"signedContributors": []}`, and point the workflow at it.

The workflow runs with a write token on pull requests from forks, so it must never
check out or run their code. The check is not required by the branch rules. Before merging
outside work, see that it passed and that the commit authors are real GitHub accounts:
the action compares a commit without an account by its author name alone.

## Guide paths

Run `python3 scripts/ci/check_doc_paths.py` before and after moving a folder.
Checks reads AGENTS.md and README.md anywhere and Markdown under `docs/development/`.
It checks local link targets and single paths in
code spans. Include a slash in a code path, including a trailing slash for
a directory. Use `./` or `../` for a path relative to the guide. An
unprefixed path can also start at the repository root.

Use prose for historical names and mark planned parts explicitly.
The optional `--audit` also reports paths in the decision records,
manifesto and architecture documents.

## Psyche stands alone

`check_psyche_alone.py` reads the path and the text of every tracked file. It fails on the name LINA in any spelling, and on a path into a folder of the original product that this repository does not have. `EXEMPT` in the script lists each file or identifier that must keep the name and why: applied migrations, decision records, copyright notices and the fixed SQL names of the published history. `.github/psyche-crossings.txt` is empty and must stay empty.

## Samples of ordinary coding work

`check_ergonomics.py` protects the [samples of ordinary coding work](../../contracts/ergonomics/README.md) that no safety rule may block or change. Run `python3 scripts/ci/check_ergonomics.py --base origin/main` after committing. It fails when a sample line was changed or removed, or when one of the two Rust tests that read the samples is gone. To retire a sample on purpose, add the file, the line and the reason to `contracts/ergonomics/retired.txt` with a tab between them.

## No secret and no personal data

`check_personal_data.py` reads the lines a pull request adds. It looks for home folders, host names, addresses, accounts, private keys and the tokens of common services, and for the names in the secret `PERSONAL_DATA_NAMES`. It prints the place, never the value. A pull request from a fork gets no secret, so names are not checked there.
