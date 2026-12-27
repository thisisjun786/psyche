# Licences and notices of inherited sources

The [MIT licence](../LICENSE) covers all of LINA's work, including the slot where a product plugs
in its core, except for `core/` and `apps/psyche-core/` (Psyche Core).
The [Sustainable Use License 1.0](../core/LICENSE) covers both directories except for ten
MIT-marked engine files in `core/`. Third-party material keeps its own terms and notices.

Some parts of the tree came from another project. This page
has one row for each such part (a slice): where it is, where it came from, its licence, the notice files LINA keeps
for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Checks job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what LINA does about it. It is not legal advice.

## Licence policy

The [MIT licence](../LICENSE) covers LINA's own code and text outside the two directories below, including Moirai,
Cradle, LINA's changes to Icarus, and the published SQL migrations in `crates/storage/postgres/migrations/`.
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

The terminal UI packages inherited from oh-my-pi in `agent-runtime/` keep their MIT terms.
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
Third-party code and data retain their own licences and notices. The vocabularies under the Gemma
and Kimi terms and [data of unconfirmed origin or licence](#data-in-the-engine) are not MIT licensed
by this project. [Decision 0038](decisions/0038-licence-boundary.md) explains the boundary.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terminal interface | `apps/psyche-core/terminal/` | [Localix CLI interface](https://github.com/localixai/localix-cli/tree/7abce387b7ea39979c56bc643b004237928887b6/apps/tui) and [flowdown and flowdown-widgets](https://github.com/localixai/flowdown/tree/52e2b792c16e50915c24a5edb9fca35cb4b3d7fb/crates) | MIT | `apps/psyche-core/terminal/Localix-MIT.txt`, `apps/psyche-core/terminal/Flowdown-MIT.txt` | None | repository only | Preserve both notices with the terminal. Psyche Core changes use Sustainable Use License 1.0. |
| Storage server notices | `crates/storage/postgres/server/licenses/` | PostgreSQL, pgvector and Snowball, pinned by the [storage build](../crates/storage/postgres/server/README.md) | PostgreSQL and BSD-3-Clause | `crates/storage/postgres/server/licenses/PostgreSQL.txt`, `crates/storage/postgres/server/licenses/pgvector.txt`, `crates/storage/postgres/server/licenses/Snowball-BSD-3-Clause.txt` | None | repository only | Neither LINA archive embeds the storage server. Its separate archive carries all three notices and the extracted PostgreSQL parts through `notices.sh`. |
| Hermes Agent | `core/src/permissions/policy/command/`, `agent-runtime/packages/catalog/src/compat/rules/auth/xai-oauth.kdl` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its Python approval-detection module, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-server` | Keep the notice for the whole repository and in the archive of the core, not only for the paths named here. |
| Engine | `agent-runtime/` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi), forked at `e8c09171198f8efaff4aefd54c8ce892a529b742` (19.4.6), changed by LINA. | MIT, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. Code and data from others keep their own licence (MIT, Unlicense, Apache-2.0, the zsh licence, the Gemma Terms of Use, the Kimi licences and others), named in the notice files. See [Data in the engine](#data-in-the-engine). | `agent-runtime/LICENSE`, `agent-runtime/packages/coding-agent/THIRD-PARTY-NOTICES.txt`, `agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt`, `agent-runtime/crates/builtins/LICENSE`, `agent-runtime/crates/shell/NOTICE`, `agent-runtime/packages/coding-agent/src/markit/NOTICE` | None | `lina-server`, `lina-agent-runtime` | Keep every licence and notice file where upstream has it. Each archive that holds `lina-agent-runtime` carries the six files named here. LINA's changes are MIT licensed. |
| LCM-X table layout | `crates/storage/postgres/migrations/0007_ctx_lcm.sql`, `crates/storage/postgres/migrations/0008_ctx_lcm_vectors.sql`, `crates/storage/postgres/migrations/0011_ctx_lcm_fts_match.sql`, `crates/storage/postgres/migrations/0012_ctx_lcm_like_match.sql` | [electricsheephq/lcm-x](https://github.com/electricsheephq/lcm-x). The migrations keep its table, column and index names and the effect of its triggers; the SQL functions are written for LINA. A later migration drops the tables. | MIT, Copyright (c) 2026 Stephen Schoettler | `LICENSES/LCM-X-MIT.txt` | None | `lina-server` | Keep the notice with the migrations in the server archive. |
| Work-instruction skills | `crates/method/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in `crates/method/skills/` and translated into conversation workflow parts in `crates/method/workflows/`. The writing rules in `crates/method/skills/report-document/references/korean-protocol/` come from [project820/korean-protocol](https://github.com/project820/korean-protocol) (`054f0aa2`, v0.10.1). | MIT for the three sources and LINA's text | `crates/method/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt`, `LICENSES/Korean-Protocol-MIT.txt` | None | `lina-server` | The server archive carries `crates/method/NOTICES.md` and the three MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in `crates/method/`. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does, and LINA's own licence asks for no source offer either; the public repository holds the source.
- **Ships in** names the release archives that hold code of the slice: `lina-server`, `lina-agent-runtime`, or
  `repository only`.

## Data in the engine

The checker matches the two tables below against every vocabulary file in
[the native data directory](../agent-runtime/crates/natives/data/).
The [native package notices](../agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt)
include the Gemma terms and both Kimi licences. The six files in the Engine row
travel with the archives. Other notices stay with their source files.

Test data stays out of the archives. See the [test data notices](../agent-runtime/TEST-DATA-NOTICES.txt)
and the licences beside the [ArkType fixtures](../agent-runtime/packages/omptype/test/ark/LICENSE)
and [JSON Schema tests](../agent-runtime/packages/omptype/test/fixtures/json-schema-test-suite/LICENSE).

Origin and licence confirmed:

| Data | Licence | What to know |
| --- | --- | --- |
| `qwen2.bin.zst`, `qwen3.bin.zst`, `minimax.bin.zst`, `llama4.bin.zst`, `gemma4.bin.zst` | Apache-2.0 | |
| `deepseek3.bin.zst`, `ctok_v3.bin.zst`, `ctok_v4_7.bin.zst` | MIT | |
| `glm5.bin.zst` | MIT, by its model card | Its repository has no licence file and names no copyright holder. |
| `kimi_k2.bin.zst` | Kimi K2 (Modified MIT) and Kimi K3 licences | The same file is published under both. Both set conditions for large commercial use. |
| `gemma3.bin.zst`, `gemini4.bin.zst` | Gemma Terms of Use | Not an open-source licence: it restricts use, and whoever passes the files on must pass the terms on. |
| `jev_base.bin.zst`, `jev_whole.bin.zst` | MIT | Measured and published by the oh-my-pi authors. |
| Texts of direnv, watchexec, jq and zsh, the grammar of Codex, filters from RTK | MIT, Apache-2.0 and the zsh licence | |

Origin or licence not fully confirmed:

| Data | What is known | What is not |
| --- | --- | --- |
| `cl100k_base.bin.zst`, `o200k_base.bin.zst` | The same content is published under MIT (microsoft/phi-4) and Apache-2.0 (openai/gpt-oss-20b), compared entry by entry. | A licence statement for OpenAI's own vocabulary files. |
| Rules for providers and models, `agent-runtime/packages/catalog/src/compat/rules/` | First seen in oh-my-pi, commit `dd57045396`, signed by a copyright holder of that project, which was under MIT. | What the "o2 catalog census" is, which their README names as the source. |
| Table of models and prices, `agent-runtime/packages/catalog/src/models.json` | Generated from models.dev (MIT) and the lists of the providers. | The terms of each provider's list. |
| Terminal description `xterm-256color` | The code names ncurses 6.4, which has an MIT-style licence. | Who made this version: it differs from the entry in ncurses 6.4. |

## LINA's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The MIT licence text. |
| `core/LICENSE` | The Sustainable Use License 1.0 and the core exceptions. |
| `apps/psyche-core/LICENSE` | Sustainable Use License 1.0 for Psyche Core. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Names the inherited sources for a reader of the repository. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## What a release archive carries

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) lists the files for each
inherited archive name. [The copy script](../scripts/release/add_notices.sh) keeps their
repository paths under `licenses/` so files with the same name stay separate.

Both `lina-server` and `lina-agent-runtime` carry the root MIT licence and the six notices
in the Engine row. The server also carries `core/LICENSE`, the Hermes and LCM-X notices,
the four files in the Work-instruction skills row and the additional dependency and
interface notices listed for that archive.

## What this page does not cover

Dependency notices depend on the packages each build resolves from its lockfile.

- **`lina-agent-runtime`.** The engine names its own in the two `THIRD-PARTY-NOTICES.txt` files of the engine row.
- **Rust workspace binaries.** Use the [cargo-about policy](../scripts/release/about.toml)
  to generate `CRATE-NOTICES.txt` from `Cargo.lock` at release time.
  The dependency checks in CI cover advisories, bans and sources.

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
