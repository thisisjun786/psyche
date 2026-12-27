# Licences and notices of inherited sources

The [MIT licence](../LICENSE) covers Psyche's own code and text, including the Core Slot, except for `core/` and `apps/psyche-core/` (Psyche Core).
The [Sustainable Use License 1.0](../core/LICENSE) covers both directories except for ten
MIT-marked engine files in `core/`. Third-party material keeps its own terms and notices.

Some parts of the tree came from another project. This page
has one row for each such part (a slice): where it is, where it came from, its licence, the notice files Psyche keeps
for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Checks job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what Psyche does about it. It is not legal advice.

## Licence policy

The [MIT licence](../LICENSE) covers Psyche's own code and text outside the two directories below, including Moirai,
Cradle, Icarus, and the published SQL migrations in `crates/storage/postgres/migrations/`.
The migration files retain their original bytes and checksums. The LCM-X attribution below still applies.
Keep the copyright and permission notice with copies or substantial portions of MIT material.

The [Sustainable Use License 1.0](../core/LICENSE) covers Psyche Core, the
`apps/psyche-core/` showroom. The showroom includes the command line, controller, terminal app and
assembly that connects the engines into one example agent (`apps/psyche-core/LICENSE`).
Companies may use Psyche Core internally.
Nobody may sell it or offer it as a paid service. Distribution must be free and non-commercial.

The Icarus types, outlets, loop, permission, record, model, tools, compact, children and runtime
are MIT licensed. This includes the permission checks and record mechanisms, even though
each product's core decides what to allow and what counts as fact. An MIT crate must never
depend on either core directory, even for builds and tests.

The Checks job loads the workspace in a temporary directory without either core tree.
Cargo must report MIT for each remaining package, including `crates/tools/`.
Run `python3 scripts/ci/check_ported_notices.py --test-mit` to also check all targets
and run the workspace tests and doctests there. Only the temporary lockfile changes.

The documentation in `terminal/` describes the showroom and contains no app code.

Today's `core/` also contains memory, permission, world, record and other engine code.
These parts follow the Sustainable Use License while they are there. When one moves into
an engine crate under `crates/`, it becomes MIT licensed in that same change. Only the code
that joins the parts into the example agent and its terminal app belongs in `apps/psyche-core/`.
The inherited directory will go away when its parts have moved. The ten engine files below
already carry MIT headers even though they still live there.

- `core/src/application/affection.rs`
- `core/src/application/context.rs`
- `core/src/application/friendships.rs`
- `core/src/application/inner_events.rs`
- `core/src/application/inner_layer.rs`
- `core/src/application/relationship_line.rs`
- `core/src/application/self_refiner.rs`
- `core/src/application/tastes.rs`
- `core/src/memory/impact.rs`
- `core/src/talk/bond_guard.rs`

Versions published before this change keep the terms they were published with.
Third-party code and data retain their own licences and notices. [Decision 0038](decisions/0038-licence-boundary.md) explains the boundary.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terminal interface | `apps/psyche-core/terminal/` | [Localix CLI interface](https://github.com/localixai/localix-cli/tree/7abce387b7ea39979c56bc643b004237928887b6/apps/tui) and [flowdown and flowdown-widgets](https://github.com/localixai/flowdown/tree/52e2b792c16e50915c24a5edb9fca35cb4b3d7fb/crates) | MIT | `apps/psyche-core/terminal/Localix-MIT.txt`, `apps/psyche-core/terminal/Flowdown-MIT.txt` | None | repository only | Preserve both notices with the terminal. Psyche Core changes use Sustainable Use License 1.0. |
| Storage server notices | `crates/storage/postgres/server/licenses/` | PostgreSQL, pgvector and Snowball, pinned by the [storage build](../crates/storage/postgres/server/README.md) | PostgreSQL and BSD-3-Clause | `crates/storage/postgres/server/licenses/PostgreSQL.txt`, `crates/storage/postgres/server/licenses/pgvector.txt`, `crates/storage/postgres/server/licenses/Snowball-BSD-3-Clause.txt` | None | repository only | Neither LINA archive embeds the storage server. Its separate archive carries all three notices and the extracted PostgreSQL parts through `notices.sh`. |
| Hermes Agent | `core/src/permissions/policy/command/` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its Python approval-detection module, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-server` | Keep the notice for the whole repository and in the archive of the core, not only for the paths named here. |
| LCM-X table layout | `crates/storage/postgres/migrations/0007_ctx_lcm.sql`, `crates/storage/postgres/migrations/0008_ctx_lcm_vectors.sql`, `crates/storage/postgres/migrations/0011_ctx_lcm_fts_match.sql`, `crates/storage/postgres/migrations/0012_ctx_lcm_like_match.sql` | [electricsheephq/lcm-x](https://github.com/electricsheephq/lcm-x). The migrations keep its table, column and index names and the effect of its triggers; the SQL functions are written for LINA. A later migration drops the tables. | MIT, Copyright (c) 2026 Stephen Schoettler | `LICENSES/LCM-X-MIT.txt` | None | `lina-server` | Keep the notice with the migrations in the server archive. |
| Work-instruction skills | `crates/method/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in `crates/method/skills/` and translated into conversation workflow parts in `crates/method/workflows/`. The writing rules in `crates/method/skills/report-document/references/korean-protocol/` come from [project820/korean-protocol](https://github.com/project820/korean-protocol) (`054f0aa2`, v0.10.1). | MIT for the three sources and LINA's text | `crates/method/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt`, `LICENSES/Korean-Protocol-MIT.txt` | None | `lina-server` | The server archive carries `crates/method/NOTICES.md` and the three MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in `crates/method/`. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence requires Psyche to offer source code to those who get a binary. No
  slice does. Psyche’s own licence requires no source offer either. The public repository holds the source.
- **Ships in** records the inherited archive identifier used by the notice checker. A slice marked `repository only` has no entry in that archive.

## Psyche's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The MIT licence text. |
| `core/LICENSE` | The Sustainable Use License 1.0 and the core exceptions. |
| `apps/psyche-core/LICENSE` | Sustainable Use License 1.0 for Psyche Core. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Links to the licence policy and notices. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## Inherited archive notices

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) lists the files for each
inherited archive name. [The copy script](../scripts/release/add_notices.sh) keeps their
repository paths under `licenses/` so files with the same name stay separate.

The inherited server archive carries the root MIT licence, `core/LICENSE`, the Hermes and LCM-X notices,
the four files in the Work-instruction skills row and the additional dependency and
interface notices listed for that archive.

### Check the finished archives

Set `ARCHIVE` to the server identifier in the second column of
`LICENSES/release-notices.txt`. Stage the two targets in
`stage/${ARCHIVE}-linux-arm64` and `stage/${ARCHIVE}-linux-x64`.
For each target folder, run `scripts/release/add_notices.sh "$ARCHIVE" "$FOLDER"`
and put the generated Rust dependency notices in `licenses/CRATE-NOTICES.txt`
alongside the listed files.

Run [`scripts/release/pack_archives.sh stage out`](../scripts/release/pack_archives.sh)
to pack all targets. It creates the new output directory only after every
`.tar.gz` passes. To repeat the check before publishing, run
`python3 scripts/ci/check_ported_notices.py --release-dir out` on the directory
containing only those archives.

Each archive must contain one folder matching its filename without `.tar.gz`.
Each listed notice must appear exactly once under that folder's `licenses/`
as a regular file with the same bytes as the repository copy. The checker
requires a nonempty Rust dependency notice on servers. It cannot compare
generated text with a repository copy.

## What this page does not cover

Dependency notices depend on the packages each build resolves from its lockfile.

- **Rust workspace binaries.** Use the [cargo-about policy](../scripts/release/about.toml)
  to generate `CRATE-NOTICES.txt` from `Cargo.lock` at release time.
  CI runs `cargo deny check` for advisories, bans, sources and licences.
  [The allowlist](../deny.toml) requires each third-party crate to have a
  permitted licence option. Unlicensed crates and dependencies requiring
  GPL, AGPL or non-commercial terms fail the check. The separate notice
  check verifies Psyche Core's Sustainable Use License.

K-Skill ([NomaDamas/k-skill](https://github.com/NomaDamas/k-skill)) was read at a pinned commit for the
[service reviews](../crates/method/reviews/README.md). None of its text or code is in the tree, so it has no row above. Its
default licence is MIT, and its proxy and dashboard are AGPL-3.0-only: bringing in any part needs a row first.

The LCM-X row covers the table layout its migrations name. No file in this tree names Honcho as its source. The Honcho
server and the earlier Python tree stayed in the earlier repository.

## Adding a slice

When code, text or data comes in from another project:

1. Keep its licence and notice files, or state the origin, the licence and the copyright in the file.
2. Add a row to **Slices**.
3. If an archive holds it, add its notice files to `LICENSES/release-notices.txt`.

The checker rejects missing rows, empty cells, missing paths and incomplete release lists.
It checks source markers, SPDX declarations and notice files against the table, enforces
the two core paths and their ten exceptions, and verifies the approved core terms by SHA-256.
