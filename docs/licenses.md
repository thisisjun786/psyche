# Licences and notices of inherited sources

Copyright (c) 2026 LINA

All of Psyche's own code and text is [AGPL-3.0-only](../LICENSE), including the engines, the Core Slot
and Psyche Core. A separate commercial licence is available from the copyright holder.
Third-party material keeps its own terms and notices.

Some parts of the tree came from another project. This page
has one row for each such part (a slice): where it is, where it came from, its licence, the notice files Psyche keeps
for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Checks job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what Psyche does about it. It is not legal advice.

## Licence policy

Psyche has one licence for the whole repository and a second way in for those it does not fit:

- **[AGPL-3.0-only](../LICENSE).** Anyone may use, change and sell Psyche. Whoever distributes it, or lets others
  use a modified version over a network, offers those people the source.
- **Commercial licence.** Whoever cannot meet the AGPL needs a separate licence from the copyright holder.
  The [README](../README.md#license) says how to ask.

Outside contributors sign the [CLA](../CLA.md), which lets the holder offer both. It covers the contributor's own
work. Code, text or data from someone else needs a row under [Slices](#slices) and terms that allow
a commercial licence too, so GPL and AGPL sources are not accepted.

Every manifest, `SPDX-License-Identifier` line and the root `LICENSE` say the same thing, and the Checks job
compares them. Applied SQL migrations are the exception, because they never change. Those in
`crates/storage/migrations/seat/` and `crates/storage/migrations/recall/` keep the MIT line they were published
with. Those in `crates/storage/postgres/migrations/` retain their original bytes and checksums. The LCM-X attribution below still applies.

### Psyche Core stays separate

One licence does not merge the parts. The commands, presets, T3 connection and terminal app of the example agent
belong in `apps/psyche-core/`. Engine code and assembly code that a second product could use unchanged belong
under `crates/`, and a crate there must never depend on Psyche Core, even for builds and tests.

The Checks job loads the workspace in a temporary directory without Psyche Core.
Cargo must report AGPL-3.0-only for each remaining package.
Run `python3 scripts/ci/check_ported_notices.py --test-engines` to also check all targets
and run the workspace tests and doctests there. Only the temporary lockfile changes.
One test is left out, because it checks the design map of the whole checkout.
The Rust workspace job runs the same script with `--test-second-core`. It builds and tests
`crates/second-core/`, a product with its own memory and world, where Psyche Core is not on disk.

The documentation in `terminal/` describes the terminal app and contains no app code.

Versions published before this change keep the terms they were published with.
[Decision 0009](decisions/0009-agpl-dual-license-and-cla.md) gives the reasons.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terminal interface | `apps/psyche-core/terminal/` | [Localix CLI interface](https://github.com/localixai/localix-cli/tree/7abce387b7ea39979c56bc643b004237928887b6/apps/tui) and [flowdown and flowdown-widgets](https://github.com/localixai/flowdown/tree/52e2b792c16e50915c24a5edb9fca35cb4b3d7fb/crates). The Markdown parser is the `pulldown-cmark` package. `apps/psyche-core/terminal/markdown.rs` adapts flowdown's rules for color spans, formulas and bare links. | MIT | `apps/psyche-core/terminal/Localix-MIT.txt`, `apps/psyche-core/terminal/Flowdown-MIT.txt` | None | `psyche` | Preserve both notices with the terminal. Psyche's changes are AGPL-3.0-only. |
| Storage server notices | `crates/storage/postgres/server/licenses/` | PostgreSQL, pgvector and Snowball, pinned by the [storage build](../crates/storage/postgres/server/README.md) | PostgreSQL and BSD-3-Clause | `crates/storage/postgres/server/licenses/PostgreSQL.txt`, `crates/storage/postgres/server/licenses/pgvector.txt`, `crates/storage/postgres/server/licenses/Snowball-BSD-3-Clause.txt` | None | `psyche` | The Psyche archive holds the storage server. Both it and the separate server archive carry all three notices and the extracted PostgreSQL parts through `notices.sh`. |
| Hermes Agent | `.github/actions/detect-changes/action.yml`, `scripts/ci/classify_changes.py` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). The project this tree came from began as a fork of it. The CI lanes follow its workflows. The command rules ported from its Python approval-detection module were removed with the original core. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `psyche-server` | Keep the notice for the whole repository and in the server archive, not only for the paths named here. |
| LCM-X table layout | `crates/storage/postgres/migrations/0007_ctx_lcm.sql`, `crates/storage/postgres/migrations/0008_ctx_lcm_vectors.sql`, `crates/storage/postgres/migrations/0011_ctx_lcm_fts_match.sql`, `crates/storage/postgres/migrations/0012_ctx_lcm_like_match.sql` | [electricsheephq/lcm-x](https://github.com/electricsheephq/lcm-x). The migrations keep its table, column and index names and the effect of its triggers; the SQL functions were written for the original server. A later migration drops the tables. | MIT, Copyright (c) 2026 Stephen Schoettler | `LICENSES/LCM-X-MIT.txt` | None | `psyche-server` | Keep the notice with the migrations in the server archive. |
| Work-instruction skills | `crates/packs/psys-pack-coding/skills/`, `crates/packs/psys-pack-general/skills/`, `crates/method/workflows/`, `crates/method/NOTICES.md`, `crates/packs/psys-pack-coding/NOTICES.md`, `crates/packs/psys-pack-general/NOTICES.md` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in the `skills/` of both packs and translated into conversation workflow parts in `crates/method/workflows/`. The writing rules in `crates/packs/psys-pack-general/skills/report-document/references/korean-protocol/` come from [project820/korean-protocol](https://github.com/project820/korean-protocol) (`054f0aa2`, v0.10.1). | MIT for the three sources | `crates/method/NOTICES.md`, `crates/packs/psys-pack-coding/NOTICES.md`, `crates/packs/psys-pack-general/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt`, `LICENSES/Korean-Protocol-MIT.txt` | None | `psyche-server`, `psyche` | Both archives carry the three `NOTICES.md` files and the three MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in these folders. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence requires Psyche to offer source code to those who get a binary. No
  slice does. Psyche's own licence does: whoever passes on a binary under the AGPL offers its source. The archive's
  README names the public repository, which holds it.
- **Ships in** names the archives whose notice files the checker requires. A slice marked `repository only` is in none.

## Psyche's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The unchanged AGPL-3.0 text. |
| `crates/*/LICENSE`, `apps/psyche-core/LICENSE` | Links to the root text, so that each package on crates.io carries it. |
| `CLA.md` | The agreement an outside contributor signs. |
| `crates/storage/migrations/seat/`, `crates/storage/migrations/recall/` | Applied migrations, which keep their first MIT line. A new one is AGPL-3.0-only. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Links to the licence policy and notices. |
| `docs/licenses.md` | This page. |
| `crates/packs/psys-pack-general/reviews/` | Reviews of outside services, which quote their licences. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## Archive notices

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) lists the files for each
archive name. [The copy script](../scripts/release/add_notices.sh) keeps their
repository paths under `licenses/` so files with the same name stay separate.

The inherited server archive carries the root licence, the Hermes and LCM-X notices,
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
  GPL, AGPL or non-commercial terms fail the check. Psyche's own
  published crates are the only exceptions, each by name, and the
  [package check](development/ci.md#published-packages) keeps that list exact. The separate
  notice check verifies the licence of every crate.

K-Skill ([NomaDamas/k-skill](https://github.com/NomaDamas/k-skill)) was read at a pinned commit for the
[service reviews](../crates/packs/psys-pack-general/reviews/README.md). None of its text or code is in the tree, so it has no row above. Its
default licence is MIT, and its proxy and dashboard are AGPL-3.0-only: bringing in any part needs a row first.

The LCM-X row covers the table layout its migrations name. No file in this tree names Honcho as its source. The Honcho
server and the earlier Python tree stayed in the earlier repository.

## Adding a slice

When code, text or data comes in from another project:

1. Check that its terms are permissive. GPL and AGPL material cannot be part of the commercial licence.
2. Keep its licence and notice files, or state the origin, the licence and the copyright in the file.
3. Add a row to **Slices**.
4. If an archive holds it, add its notice files to `LICENSES/release-notices.txt`.

The checker rejects missing rows, empty cells, missing paths and incomplete release lists.
It checks source markers, SPDX declarations and notice files against the table, and verifies
the root licence text by SHA-256.
