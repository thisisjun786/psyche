# Licences and notices of inherited sources

The [MIT licence](../LICENSE) covers Psyche's own code and text, including the Core Slot, except for `apps/psyche-core/` (Psyche Core).
The [Sustainable Use License 1.0](../apps/psyche-core/LICENSE) covers that directory. Third-party material keeps its own terms and notices.

Some parts of the tree came from another project. This page
has one row for each such part (a slice): where it is, where it came from, its licence, the notice files Psyche keeps
for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Checks job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what Psyche does about it. It is not legal advice.

## Licence policy

The [MIT licence](../LICENSE) covers Psyche's own code and text outside Psyche Core, including Moirai,
Cradle, Icarus, and the published SQL migrations in `crates/storage/postgres/migrations/`.
The migration files retain their original bytes and checksums. The LCM-X attribution below still applies.
Keep the copyright and permission notice with copies or substantial portions of MIT material.

The [Sustainable Use License 1.0](../apps/psyche-core/LICENSE) covers Psyche Core, the
`apps/psyche-core/` showroom. The showroom includes the command line, controller, terminal app, T3
connection and the presets that turn the engines into one example agent (`apps/psyche-core/LICENSE`).
Companies may use Psyche Core internally.
Nobody may sell it or offer it as a paid service. Distribution must be free and non-commercial.

The Icarus types, outlets, loop, permission, record, model, tools, compact, children and runtime
are MIT licensed. This includes the permission checks and record mechanisms, even though
each product's core decides what to allow and what counts as fact. The assembly kit in `crates/kit/`
is MIT licensed too. It holds the privacy exclusions, background supervision, engine rights and
other assembly code that any core needs. An MIT crate must never
depend on Psyche Core, even for builds and tests.

The Checks job loads the workspace in a temporary directory without Psyche Core.
Cargo must report MIT for each remaining package, including `crates/tools/`.
Run `python3 scripts/ci/check_ported_notices.py --test-mit` to also check all targets
and run the workspace tests and doctests there. Only the temporary lockfile changes.
One test is left out, because it checks the design map of the whole checkout.
The Rust workspace job runs the same script with `--test-second-core`. It builds and tests
`crates/second-core/`, a product with its own memory and world, where Psyche Core is not on disk.

The documentation in `terminal/` describes the showroom and contains no app code.

Only the commands, presets and terminal app of the example agent belong in `apps/psyche-core/`.
Engine code and assembly code that a second product could use unchanged belong in an MIT crate
under `crates/`.

Versions published before this change keep the terms they were published with.
Third-party code and data retain their own licences and notices. [Decision 0008](decisions/0008-licence-boundary.md) explains the boundary.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terminal interface | `apps/psyche-core/terminal/` | [Localix CLI interface](https://github.com/localixai/localix-cli/tree/7abce387b7ea39979c56bc643b004237928887b6/apps/tui) and [flowdown and flowdown-widgets](https://github.com/localixai/flowdown/tree/52e2b792c16e50915c24a5edb9fca35cb4b3d7fb/crates). The Markdown parser is the `pulldown-cmark` package. `apps/psyche-core/terminal/markdown.rs` adapts flowdown's rules for color spans, formulas and bare links. | MIT | `apps/psyche-core/terminal/Localix-MIT.txt`, `apps/psyche-core/terminal/Flowdown-MIT.txt` | None | `psyche` | Preserve both notices with the terminal. Psyche Core changes use Sustainable Use License 1.0. |
| Storage server notices | `crates/storage/postgres/server/licenses/` | PostgreSQL, pgvector and Snowball, pinned by the [storage build](../crates/storage/postgres/server/README.md) | PostgreSQL and BSD-3-Clause | `crates/storage/postgres/server/licenses/PostgreSQL.txt`, `crates/storage/postgres/server/licenses/pgvector.txt`, `crates/storage/postgres/server/licenses/Snowball-BSD-3-Clause.txt` | None | `psyche` | The Psyche archive holds the storage server. Both it and the separate server archive carry all three notices and the extracted PostgreSQL parts through `notices.sh`. |
| Hermes Agent | `.github/actions/detect-changes/action.yml`, `scripts/ci/classify_changes.py` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). The project this tree came from began as a fork of it. The CI lanes follow its workflows. The command rules ported from its Python approval-detection module were removed with the original core. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `psyche-server` | Keep the notice for the whole repository and in the server archive, not only for the paths named here. |
| LCM-X table layout | `crates/storage/postgres/migrations/0007_ctx_lcm.sql`, `crates/storage/postgres/migrations/0008_ctx_lcm_vectors.sql`, `crates/storage/postgres/migrations/0011_ctx_lcm_fts_match.sql`, `crates/storage/postgres/migrations/0012_ctx_lcm_like_match.sql` | [electricsheephq/lcm-x](https://github.com/electricsheephq/lcm-x). The migrations keep its table, column and index names and the effect of its triggers; the SQL functions were written for the original server. A later migration drops the tables. | MIT, Copyright (c) 2026 Stephen Schoettler | `LICENSES/LCM-X-MIT.txt` | None | `psyche-server` | Keep the notice with the migrations in the server archive. |
| Work-instruction skills | `crates/method/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in `crates/method/skills/` and translated into conversation workflow parts in `crates/method/workflows/`. The writing rules in `crates/method/skills/report-document/references/korean-protocol/` come from [project820/korean-protocol](https://github.com/project820/korean-protocol) (`054f0aa2`, v0.10.1). | MIT for the three sources and the project's own text | `crates/method/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt`, `LICENSES/Korean-Protocol-MIT.txt` | None | `psyche-server`, `psyche` | Both archives carry `crates/method/NOTICES.md` and the three MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in `crates/method/`. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence requires Psyche to offer source code to those who get a binary. No
  slice does. Psyche’s own licence requires no source offer either. The public repository holds the source.
- **Ships in** names the archives whose notice files the checker requires. A slice marked `repository only` is in none.

## Psyche's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The MIT licence text. Its copyright line names LINA, the holder of the original work. |
| `apps/psyche-core/LICENSE` | Sustainable Use License 1.0 for Psyche Core, with the same copyright holder. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Links to the licence policy and notices. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## Archive notices

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) lists the files for each
archive name. [The copy script](../scripts/release/add_notices.sh) keeps their
repository paths under `licenses/` so files with the same name stay separate.

The inherited server archive carries the root MIT licence, `apps/psyche-core/LICENSE`, the Hermes and LCM-X notices,
the four files in the Work-instruction skills row and the additional dependency and
interface notices listed for that archive.

The Psyche archive carries the files marked `psyche`. [Its build](../scripts/release/README.md)
adds `CRATE-NOTICES.txt` and the licence and third-party notices of ONNX Runtime,
which `psyche` links from a binary, and runs the check below before it writes
the archive. PostgreSQL keeps its own notices in `postgres/licenses/`.
A product keeps the notices of its parts in its own folder.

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
the Psyche Core path, and verifies its approved terms and scope note by SHA-256.
