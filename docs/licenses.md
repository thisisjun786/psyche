# Licences and notices of inherited sources

The [MIT licence](../LICENSE) covers all of LINA's work, including the slot where a product plugs
in its core, except for `core/` and the planned `crates/core/` directory for Psyche Core.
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

The [Sustainable Use License 1.0](../core/LICENSE) covers Psyche Core, the planned
`crates/core/` showroom. The showroom includes the command line, controller, terminal app and
assembly that connects the engines into one example agent. Copy `core/LICENSE` to
`crates/core/LICENSE` with the first file in that folder. Companies may use Psyche Core internally.
Nobody may sell it or offer it as a paid service. Distribution must be free and non-commercial.

The Icarus types, outlets, loop, permission, record, model, tools, compact, children and runtime
are MIT licensed. This includes the permission checks and record mechanisms, even though
each product's core decides what to allow and what counts as fact. An MIT crate must never
depend on either core directory, even for builds and tests.
The terminal UI packages inherited from oh-my-pi in `agent-runtime/` keep their MIT terms.
The documentation in `terminal/` describes the showroom and contains no app code.

Today's `core/` also contains memory, permission, world, record and other engine code.
These parts follow the Sustainable Use License while they are there. When one moves into
an engine crate under `crates/`, it becomes MIT licensed in that same change. Only the code
that joins the parts into the example agent and its terminal app belongs in `crates/core/`.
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
| Storage server notices | `crates/storage/postgres/server/licenses/` | PostgreSQL, pgvector and Snowball, pinned by the [storage build](../crates/storage/postgres/server/README.md) | PostgreSQL and BSD-3-Clause | `crates/storage/postgres/server/licenses/PostgreSQL.txt`, `crates/storage/postgres/server/licenses/pgvector.txt`, `crates/storage/postgres/server/licenses/Snowball-BSD-3-Clause.txt` | None | repository only | Neither LINA archive embeds the storage server. Its separate archive carries all three notices and the extracted PostgreSQL parts through `notices.sh`. |
| Hermes Agent | `core/src/permissions/policy/command/`, `agent-runtime/packages/catalog/src/compat/rules/auth/xai-oauth.kdl` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its Python approval-detection module, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-server` | Keep the notice for the whole repository and in the archive of the core, not only for the paths named here. |
| Engine | `agent-runtime/` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi), forked at `e8c09171198f8efaff4aefd54c8ce892a529b742` (19.4.6), changed by LINA (`docs/core/engine.md`). | MIT, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. Code and data from others keep their own licence (MIT, Unlicense, Apache-2.0, the zsh licence, the Gemma Terms of Use, the Kimi licences and others), named in the notice files. See [Data in the engine](#data-in-the-engine). | `agent-runtime/LICENSE`, `agent-runtime/packages/coding-agent/THIRD-PARTY-NOTICES.txt`, `agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt`, `agent-runtime/crates/builtins/LICENSE`, `agent-runtime/crates/shell/NOTICE`, `agent-runtime/packages/coding-agent/src/markit/NOTICE` | None | `lina-server`, `lina-agent-runtime` | Keep every licence and notice file where upstream has it. Each archive that holds `lina-agent-runtime` carries the six files named here. LINA's changes are MIT licensed. |
| LCM-X table layout | `crates/storage/postgres/migrations/0007_ctx_lcm.sql`, `crates/storage/postgres/migrations/0008_ctx_lcm_vectors.sql`, `crates/storage/postgres/migrations/0011_ctx_lcm_fts_match.sql`, `crates/storage/postgres/migrations/0012_ctx_lcm_like_match.sql` | [electricsheephq/lcm-x](https://github.com/electricsheephq/lcm-x). The migrations keep its table, column and index names and the effect of its triggers; the SQL functions are written for LINA. A later migration drops the tables. | MIT, Copyright (c) 2026 Stephen Schoettler | `LICENSES/LCM-X-MIT.txt` | None | `lina-server` | `lina-core` embeds every migration, so the archive carries the notice. |
| Work-instruction skills | `crates/method/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in `crates/method/skills/` and translated into conversation workflow parts in `crates/method/workflows/`. The writing rules in `crates/method/skills/report-document/references/korean-protocol/` come from [project820/korean-protocol](https://github.com/project820/korean-protocol) (`054f0aa2`, v0.10.1). | MIT for the three sources and LINA's text | `crates/method/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt`, `LICENSES/Korean-Protocol-MIT.txt` | None | `lina-server` | `lina-core` compiles in `crates/method/` texts, so the `lina-server` archive carries `crates/method/NOTICES.md` and the three MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in `crates/method/`. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does, and LINA's own licence asks for no source offer either; the public repository holds the source.
- **Ships in** names the release archives that hold code of the slice: `lina-server`, `lina-agent-runtime`, or
  `repository only`.

## Data in the engine

The engine holds data as well as code. The notice files of its row have a text for each group below.
`agent-runtime/TEST-DATA-NOTICES.txt` covers test data, which no archive holds.

Origin and licence confirmed:

| Data | Licence | What to know |
| --- | --- | --- |
| Vocabularies qwen2, qwen3, minimax, llama4 and gemma4 | Apache-2.0 | |
| Vocabularies deepseek3 and ctok | MIT | |
| Vocabulary glm5 | MIT, by its model card | Its repository has no licence file and names no copyright holder. |
| Vocabulary kimi_k2 | Kimi K2 (Modified MIT) and Kimi K3 licences | The same file is published under both. Both set conditions for large commercial use. |
| Vocabularies gemma3 and gemini4 | Gemma Terms of Use | Not an open-source licence: it restricts use, and whoever passes the files on must pass the terms on. |
| Vocabularies jev_base and jev_whole | MIT | Measured and published by the oh-my-pi authors. |
| Texts of direnv, watchexec, jq and zsh, the grammar of Codex, filters from RTK | MIT, Apache-2.0 and the zsh licence | |

Origin or licence not fully confirmed:

| Data | What is known | What is not |
| --- | --- | --- |
| Vocabularies cl100k_base and o200k_base | The same content is published under MIT (microsoft/phi-4) and Apache-2.0 (openai/gpt-oss-20b), compared entry by entry. | A licence statement for OpenAI's own vocabulary files. |
| Rules for providers and models, `agent-runtime/packages/catalog/src/compat/rules/` | First seen in oh-my-pi, commit `dd57045396`, signed by a copyright holder of that project, which was under MIT. | What the "o2 catalog census" is, which their README names as the source. |
| Table of models and prices, `agent-runtime/packages/catalog/src/models.json` | Generated from models.dev (MIT) and the lists of the providers. | The terms of each provider's list. |
| Terminal description `xterm-256color` | The code names ncurses 6.4, which has an MIT-style licence. | Who made this version: it differs from the entry in ncurses 6.4. |

## LINA's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The MIT licence text. |
| `core/LICENSE` | The Sustainable Use License 1.0 and the core exceptions. |
| `crates/core/LICENSE` | Sustainable Use License 1.0 for Psyche Core. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Names the inherited sources for a reader of the repository. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## What a release archive carries

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) is the one list a release job reads. Each line is
a path in this repository and the archives that must hold a copy of that file. An archive keeps the file under the
same path, below a folder for licences, so that two files named `LICENSE` do not collide.

| Archive | Holds | Files |
| --- | --- | --- |
| `lina-server` | For each Linux target: `lina-core`, `lina-node`, `lina-telegram`, the `lina-agent-runtime` built for it and the web app's build (`app/`). | `LICENSE`, `core/LICENSE`, `LICENSES/Hermes-MIT.txt`, `LICENSES/LCM-X-MIT.txt`, the six files of the engine row, `crates/method/NOTICES.md`, `LICENSES/Apache-2.0.txt`, the five files of the chat parts row, `LICENSES/Pretendard-OFL-1.1.txt`, `LICENSES/Lucide-ISC.txt`, and the two notice files the build makes (below) |
| `lina-agent-runtime` | For macOS arm64: `lina-agent-runtime` alone. | `LICENSE`, the six files of the engine row |

There is no archive of the native app under `apps/native/`. Whether that app can go to TestFlight and the App Store
under its licences is an open question for legal review (#510):
[the question and its sources](research/510-app-store-licences.md).

## What this page does not cover

The packages a build resolves from a lockfile are dependencies, not slices of this tree. Most of their licences ask
for their notice in a binary too, and no file in the tree can hold those notices, because the lockfile decides them.
The release job makes that file at build time. What each build links, as the lockfiles stand:

- **`lina-agent-runtime`.** The engine names its own in the two `THIRD-PARTY-NOTICES.txt` files of the engine row.
- **`lina-core` and the binaries beside it.** The crates of `Cargo.lock`. The release job generates
  `CRATE-NOTICES.txt` for them, and `deny.toml` does not check licences.
- **The web app.** The nine packages `apps/package.json` depends on and what they pull in, about 150 packages in
  `apps/package-lock.json`: most are MIT, ISC or BSD-3-Clause. Some are Apache-2.0 (`pdfjs-dist`, `docx-preview`,
  `xlsx`, `echarts`, `chevrotain`), which is why the `lina-server` archive carries `LICENSES/Apache-2.0.txt`. Four give a
  choice, and LINA takes the first named here: `dompurify` (Apache-2.0 or MPL-2.0), `qr` (MIT or Apache-2.0), `jszip` (MIT or
  GPL-3.0-or-later), `elkjs` (GPL-3.0-or-later or EPL-2.0). `khroma` states no licence in the lockfile; its
  repository must be read before a release names it.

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
