# Module map

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines. The [Rust workspace](../../Cargo.toml) contains libraries and tools under `crates/` and the built-in application under `apps/psyche-core/`. The package tables follow the current manifests and show which parts of Psyche share each package. Engines and the Core Slot never depend on Psyche Core. See [the licence and separation rules](../decisions/0009-agpl-dual-license-and-cla.md).

## First public release

All workspace packages currently set `publish = false`. Build the [local commands](../../README.md#try-it) from this checkout.
For the first public alpha, the [release plan](../DESIGN-MAP.md) calls for
`psyche-system` as the main package, `psys` as the CLI and `psys-*` for individual engine packages.

1. Just before release, record the GitHub and crates.io checks for each proposed name and the trademark review in each target country. Include RIYA and potential confusion with Psyche Network and SnoutData Psyche. An available name is not a reservation.
2. Update package names, dependency versions, binary targets, installation instructions and this table together. Resolve Git-only dependencies before enabling publication. Avoid the `-sys` suffix, which usually indicates a native library binding.
3. Release the working packages together. Never publish placeholders to reserve names. In a clean environment, install the CLI, add the main and individual library packages to a sample project and exercise a real feature of each.

## Engines

| Engine | What runs today |
| --- | --- |
| **Icarus** | Runs sessions, model calls, tools, compaction and child sessions. |
| **Pieria** | Compiles product definitions into instructions and supplies context to Icarus. |
| **Moirai** | Records and recalls memories, tracks sources and ranks evidence in `crates/cognition/src/mind/` and `crates/cognition/src/moirai/`. |
| **Cradle** | Runs daily life and drawing through `crates/world/src/life/` and `crates/world/src/draw/`. |
| **Mnemosyne** | Owns every database table and migration, including those of products, with backup, restore, withdrawal, the bundled PostgreSQL build and large files. |
| **Larnax** | Selects reviewed methods and pins a version for each run. Hosts supply the tools and verify results. |
| **RIYA** | The [built-in gateway](../../model-gateway/README.md) implements Chat Completions in `psyche-model`. The mock server supplies scripted replies for tests. |

## Layers

| Layer | Packages | May use |
| --- | --- | --- |
| Contracts | `psyche-types`, `psyche-outlets` | Only a lower contract |
| Engines | `psyche-behavior`, `psyche-cognition`, `psyche-world`, `psyche-model`, `psyche-storage`, `psyche-method` | Contracts, never another engine or the runtime |
| Runtime and adapters | `psyche-runtime` with its helper crates, `psyche-seat-pg`, `psyche-recall-pg`, `psyche-embed` | Contracts. The runtime uses no engine. An adapter names the one engine it serves and storage |
| Assembly | `psyche-kit` | Contracts, the runtime and its helper crates. It names no engine |
| Applications | `psyche-core`, `psyche-second-core`, `psyche-mind-cli` | Everything they assemble |

[The layer check](ci.md#the-crates) lists the exact edges of every package.

## Core and product contract

The **Core Slot** is the contract a product core implements to connect the engines. An **Outlet** names a point in a run, such as the arrival of a message. A **Plug** supplies behavior at that point. The core checks proposals and commits records. A Plug cannot grant permission or prevent a stop ([0005](../decisions/0005-psyche-proposes-core-commits.md)).

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psyche-core` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Psyche Core | AGPL-3.0-only | Built-in Psyche Core, which assembles the engines and provides `psyche` and `psyche-terminal` |
| `psyche-kit` | [`crates/kit/`](../../crates/kit/README.md) | Core Slot | AGPL-3.0-only | Assembly any core can use: privacy exclusions, background supervision, engine rights, withdrawal, memory actions and tool binding |
| `psyche-second-core` | [`crates/second-core/`](../../crates/second-core/README.md) | Core Slot | AGPL-3.0-only | A small product with its own memory and world. CI runs it without Psyche Core on disk |
| `psyche-contract` | [`crates/contract/`](../../crates/contract/README.md) | Core Slot | AGPL-3.0-only | Product declarations including `made_for`, features, agents, world, texts and methods |
| `psyche-outlets` | [`crates/outlets/`](../../crates/outlets/README.md) | Core Slot | AGPL-3.0-only | Outlet and Plug interfaces, private runs, models, session storage and engine commits. Its `requests` feature adds journal replay, request encoding, usage and budget contracts |
| `psyche-permission` | [`crates/permission/`](../../crates/permission/README.md) | Core Slot | AGPL-3.0-only | Checks exact outward acts and user decisions against host policy |

Shared schemas and the module graph live in [`contracts/`](../../contracts/README.md). The [Psyche Terminal guide](../../terminal/README.md) covers the `psyche-terminal` command included with Psyche Core.

## Icarus runtime workspace crates

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psyche-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Icarus | AGPL-3.0-only | Combines the loop, Outlets, journal, permissions and tools. It holds [child sessions](../../crates/runtime/src/children/README.md) and [compaction](../../crates/runtime/src/compact/README.md) |
| `psyche-types` | [`crates/types/`](../../crates/types/README.md) | Icarus | AGPL-3.0-only | Shared identities, calls, journal entries, child recovery and model data |
| `psyche-loop` | [`crates/loop/`](../../crates/loop/README.md) | Icarus | AGPL-3.0-only | State transitions for run events and host effects |
| `psyche-record` | [`crates/record/`](../../crates/record/README.md) | Icarus | AGPL-3.0-only | File-backed session journals, crash recovery and durable approval records |
| `psyche-model` | [`crates/model/`](../../crates/model/README.md) | Icarus, RIYA | AGPL-3.0-only | RIYA transport, subscriptions, stream collection, the budget ledger and judgments |
| `psyche-tools` | [`crates/tools/`](../../crates/tools/README.md) | Icarus | AGPL-3.0-only | Tool runner and `psyche-worker` helper |
| `psyche-masking` | [`crates/masking/`](../../crates/masking/README.md) | Icarus | AGPL-3.0-only | Secret and personal data masking |

Code that only the runtime uses is a module of `psyche-runtime`. Two small packages stay separate for a reason. `psyche-loop` builds with `no_std` and takes no external library, which a module could not enforce. `psyche-masking` uses no other Psyche package, so any program can mask text with it.

## Other engines and adapters

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psyche-behavior` | [`crates/behavior/`](../../crates/behavior/README.md) | Pieria | AGPL-3.0-only | Pieria instruction and context Plugs |
| `psyche-cognition` | [`crates/cognition/`](../../crates/cognition/README.md) | Moirai | AGPL-3.0-only | Moirai memory ledger, worker, ontology and recall |
| `psyche-mind-cli` | [`crates/mind-cli/`](../../crates/mind-cli/README.md) | Moirai | AGPL-3.0-only | The `psyche-mind` command for working with a local memory ledger |
| `psyche-recall-pg` | [`crates/recall-pg/`](../../crates/recall-pg/README.md) | Mnemosyne, Moirai | AGPL-3.0-only | PostgreSQL and pgvector recall store for Moirai |
| `psyche-embed` | [`crates/embed/`](../../crates/embed/README.md) | Moirai | AGPL-3.0-only | Embedding client for recall indexing |
| `psyche-world` | [`crates/world/`](../../crates/world/README.md) | Cradle | AGPL-3.0-only | Cradle simulation and drawing worker |
| `psyche-storage` | [`crates/storage/`](../../crates/storage/README.md) | Mnemosyne | AGPL-3.0-only | Mnemosyne storage and recovery |
| `psyche-seat-pg` | [`crates/seat-pg/`](../../crates/seat-pg/README.md) | Mnemosyne | AGPL-3.0-only | PostgreSQL session storage and commit Outlets |
| `psyche-method` | [`crates/method/`](../../crates/method/README.md) | Larnax | AGPL-3.0-only | Larnax method selection, package review, kit checks and the design map |
| `psyche-mock-gateway` | [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | RIYA | AGPL-3.0-only | Local HTTP server for deterministic model tests |

## Older parts that stay

These parts predate the current engines. Each still reads stored data or serves a documented setting. Remove one only after its condition holds.

| Part | Who still uses it | Remove it when |
| --- | --- | --- |
| [Migrations of the original store](../store.md#migrations) in `crates/storage/postgres/migrations/` | Stores created before Psyche Core, `crates/storage/tests/upgrade.sh`, and the restore test for dependency tables. No Psyche program contains them, and `tests/ci/test_original_store.py` keeps it so | No such store is left to upgrade or restore. Then move the files to an archive repository together with that rehearsal and the migration checks |
| Short-fact worker, `Moirai` and `Recall` in `crates/cognition/src/moirai/` | `PSYCHE_MIND=off`, the [evaluation baseline](../../apps/psyche-core/README.md#memory-worker) and cores that use memory without Mind | A release has dropped the setting. Keep `Remember` and the readers of saved facts, because Mind uses them |
| Planned simulation, `World` in `crates/world/src/draw/` and `crates/world/src/schedule.rs` | A `cradle.json` that holds an array, and the assembly kit's tests | A release converts such plans to a village. Keep the answer parser and memory checks in that folder, because `Living` uses them |

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine (Moirai) interprets an agent's permitted observations and owns what they mean to it, including affection, friendship and tastes ([0005](../decisions/0005-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.
