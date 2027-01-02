# CI

`.github/workflows/ci.yml` runs on every pull request to `main` and every push there. What it leaves out, and why, is in [not-running-yet.md](not-running-yet.md).

| Job | What it does |
| --- | --- |
| **Checks** | The scripts in `scripts/ci/` that can run here, and their tests |
| **Rust** | Format, Clippy and tests for the root workspace and `tests/icarus-replay/`. `Rust umbrella` boots a core without optional parts and builds [each assembly alone](#the-features-of-the-umbrella) |
| **PostgreSQL seat** | Storage and recall checks, including conversation order after the memory CLI withdraws a line and restarts. A separate job builds the PostgreSQL that Psyche ships and [updates between two versions](#updates-and-archives) |
| **Toolbox** | Tests of the skills |

Every push has its own run. A newer commit to a pull request replaces its previous run.

On pull requests, pushes and manual runs, two runners build Psyche Core
and two build all other workspace packages. Each pair splits its tests by
nextest hash. A new package automatically joins the second group.
Formatting, dependency checks and doctests run on the first runner, Clippy
on the second. Rust umbrella checks the independent core.

The three PostgreSQL servers run storage and recall, recovery and local
selection, and the year of memory activity followed by corpus tests.
A PR changing only the independent tests in `SEAT_ONLY_TESTS` can skip the
separate update rehearsal. The seat tests still run. Pushes, full dispatches
and unreadable or empty diffs always select both jobs. Scope Canary reports
a missed update separately from a missed seat test.

The required gates wait for every partition. Automatic recovery checks the
same partitions and failures on both attempts. Multiple partitions can
identify one failure only when each reports the same single compiler error
at the same source location.

## Compare two full CI attempts

Set `RUN` to the Actions run ID. For each group, read the job count, number
of unsuccessful jobs, longest duration and elapsed span in seconds. Compare
the same event and attempt, including the first failed attempt before a retry.
A full run has four workspace jobs, three seat jobs and one update job.

```sh
gh api "repos/{owner}/{repo}/actions/runs/$RUN/attempts/1/jobs?per_page=100" | jq -r '
def seconds: (.completed_at | fromdateiso8601) - (.started_at | fromdateiso8601);
def group: .name | sub(" [(][0-9]+/[0-9]+[)]$"; "");
.jobs | group_by(group)[]
| [(.[0] | group), length, (map(select(.conclusion != "success")) | length),
   (map(seconds) | max), ((map(.completed_at) | max | fromdateiso8601) -
                          (map(.started_at) | min | fromdateiso8601))] | @tsv'
```

## Store migrations

Checks runs `python3 scripts/ci/check_release_migrations.py --base HEAD^1` on the merge commit.
Files already on the base must keep their names and contents. New migrations must preserve
stored data and use distinct numbers above the highest on the base. Each schema under
`crates/storage/migrations/` has its own sequence (`001.sql` or `001_name.sql`).
The original store under `crates/storage/postgres/migrations/` has a separate four-digit sequence.

## Design map

Run `bash scripts/ci/check_design_map.sh` from the workspace root to repeat
the Checks job. It uses Cargo and the locked `psyche-design-map` binary to
validate the map and its evidence, then render and verify a temporary summary.
A shallow checkout, such as the one in CI, also asks `origin` whether the commit
of every proof exists.
Use `--root DIR` or `--repo DIR` to check another checkout. Fix errors in
`.design-map/` and leave `docs/DESIGN-MAP.md` out of feature PRs.

On pull requests, `Checks` also runs
`python3 scripts/ci/check_design_map_doc.py --base HEAD^1 --head HEAD --event pull_request --head-ref "$HEAD_REF"`,
which rejects changes to `docs/DESIGN-MAP.md` unless the PR comes from
`automation/design-map-summary` (the branch maintained by `sync-design-map-doc.yml`).
Run `python3 -m pytest tests/ci/test_check_design_map_doc.py` to test the check.

Verify Card runs the same native check and reports the paths flagged by
Changes. A separate job updates the PR comment without checking out PR code.
Review Gate, workflow lint and Scope Canary also run from this repository.

To decline a P2 or P3 review finding, a maintainer replies `Declined: <reason>`
and resolves the thread. Then rerun the failed Review Gate job. It passes
without a new commit. An open thread, a P0 or P1 finding and a finding written
in the review body still block.

Scope Canary replays the PR classifier on each first-parent diff after a
failure on `main` and reports missed lanes on the affected PRs.

At the end of a work cycle and before a new design dialogue, a maintainer starts
[Sync design map summary](../../.github/workflows/sync-design-map-doc.yml) with
`gh workflow run sync-design-map-doc.yml`. It never runs on a push. It uses
the same script with `--write-doc` to regenerate and verify
`docs/DESIGN-MAP.md` in the latest `main` checkout. It updates one summary-only
PR and enables auto-merge under the usual checks and review.

## Updates and archives

`PostgreSQL update run` builds the shipped PostgreSQL from source, or takes it
from the cache while its folder is unchanged. It then runs
`apps/psyche-core/tests/update.sh`, which builds this version and a later one
with one more migration, updates between them and goes back. Both directions are
interrupted at every step, for single programs and for whole archives.
Both archives are prepared in separate directories while Cargo builds the
test binaries. CI also prepares the database unit tests during this interval. The two suites start only after all three preparations succeed.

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

Require merge commits, resolved conversations and the four checks above from GitHub Actions, with no bypass. Enable **Allow GitHub Actions to create and approve pull requests**. The device creates PRs and never approves them.

`Checks` uses the newest completed result on `main`. A running push leaves the previous result in effect, and so does a first failure while the device is still working on it. If the device has stopped or never started without a retry, the first failure counts. A failed retry or cancellation blocks ordinary PRs. After a cancelled push,
Checks waits up to six minutes for a newer push already queued or running and checks
the latest completed result again. A cancellation by itself never passes. A verified full Actions bot dispatch on a newer commit can supply the result after a token merge. Probes never count. If GitHub cannot provide a result, the gate stops.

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
dependencies of every workspace package. [`contracts/module-graph.json`](../../contracts/module-graph.json)
is the only list. A package that is not in it fails the check, even without dependencies,
so add a new one together with the packages it may use. `Checks` uses
`cargo metadata --format-version 1 --no-deps --offline`
to read declarations without fetching or building dependencies.

The same check reads independent Cargo workspaces, including replay.
No engine may depend on `apps/psyche-core/`, including through build, development or
target-specific dependencies. The showroom can depend on the engines it assembles.

Each crate has one entry, under the module that owns it:

- `uses` names the workspace crates it may use, and `tests_use` those that only its tests may.
- `path` is its folder, and `note` says why an exception is there.

`python3 scripts/ci/check_module_graph.py` derives from the same entries which module may
use which. It refuses a cycle between modules, a workspace crate without a module, and
unused `uses` or `tests_use` edges declared in `contracts/module-graph.json`.

`invariants` in the same file holds the rules that no entry may break. There, every package has
one place: a module in `separate_modules`, a PostgreSQL adapter in `adapters`, the Core Slot in
`core_slot` or `applications`. No entry can

- join two modules, also not in tests. Only Tethys and Theia share `psys-connector-runner`.
- let an adapter use more than the module it serves, storage and the contracts.
- turn the kernel around. Use goes one way: the contracts, `psys-permission`, Icarus, `psys-kit`.
- give a crate in `without_engines` any module but Icarus and Daedalus.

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
its feature, and a new module to `MODULES` in the script. `LIGHT` names the packages that a part
promises to do without, such as SQLite for `fleet-ledger`. `Checks` runs this on every change.

With `--build` it also type-checks no features, `tools`, `pg`, `fleet-ledger`, `surface-browser`, each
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

## Table definitions

Run `python3 scripts/ci/check_table_ddl.py` from the root. It fails when production
SQL (`CREATE TABLE` / `ALTER TABLE`) appears in `.rs` string literals or `.sql` files
outside `crates/storage/`, skipping comments, `#[cfg(test)]` items, `tests.rs` files,
tests, and examples. Only the local SQLite stores listed in `ALLOWED`
(`crates/fleet/src/spool.rs`, `crates/fleet/src/sqlite.rs`, and `crates/mind-cli/src/ledger.rs`)
are exempted, and stale entries in `ALLOWED` also fail. Run
`python3 -m pytest tests/ci/test_check_table_ddl.py` to test the check.

## Published packages

`python3 scripts/ci/check_packages.py` reads the same Cargo declarations. Every package that
is not marked `publish = false` needs its crates.io fields, the licence text in its own folder
and the exact workspace version on each package it uses. A development dependency names only
its path, because Cargo then leaves it out of the archive. `deny.toml` and
`scripts/release/about.toml` must accept the AGPL for exactly these packages. `--order` prints the
[order of an upload](versioning.md#making-a-release).

The script also refuses a library that `psyche-system`, `psys` and `psys-second-core` do not
reach through normal or build dependencies. Use in tests alone does not count. `UNUSED` in the
script lists the exceptions with their reasons. Wire a new library instead of adding it there.

## The second core

`python3 scripts/ci/check_ported_notices.py --test-second-core` copies the
crates to a temporary folder without `apps/` and runs the tests of
[`psys-second-core`](../../crates/second-core/README.md) there. Rust umbrella
runs it. A failure means that a product can no longer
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
