# Module map

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines. The [Rust workspace](../../Cargo.toml) contains libraries and tools under `crates/` and the built-in application under `apps/psyche-core/`. The tables below use the package names in today's manifests.

## First public release

Keep using the package names below and the `psyche` command for local builds.
For the first public alpha, the [release plan](../DESIGN-MAP.md) calls for
`psyche-system` as the main package, `psys` as the CLI and `psys-*` for individual engine packages.

1. Just before release, record the GitHub and crates.io checks for each proposed name and the trademark review in each target country. Include RIYA and potential confusion with Psyche Network and SnoutData Psyche. An available name is not a reservation.
2. Rename the workspace packages and update their dependencies and this table together. Avoid the `-sys` suffix, which usually indicates a native library binding.
3. Release the working packages together. Never publish placeholders to reserve names. In a clean environment, install the CLI, add the main and individual library packages to a sample project and exercise a real feature of each.

## Engines

| Engine | What runs today |
| --- | --- |
| **Icarus** | Runs sessions, model calls, tools, compaction and child sessions. |
| **Pieria** | Compiles product definitions into instructions and supplies context to Icarus. |
| **Moirai** | Records and recalls memories, tracks sources and ranks evidence in `crates/cognition/src/mind/` and `crates/cognition/src/moirai/`. |
| **Cradle** | Runs daily life and drawing through `crates/world/src/life/` and `crates/world/src/draw/`. |
| **Mnemosyne** | Maintains database schemas, migrations, recovery, the bundled PostgreSQL build and large files. |
| **Larnax** | Selects reviewed methods and pins a version for each run. Hosts supply the tools and verify results. |
| **RIYA** | [`model-gateway/`](../../model-gateway/README.md) describes the planned gateway. The workspace includes a mock for tests. |

## Core and product contract

The **Core Slot** is the contract a product core implements to connect the engines. An **Outlet** names a point in a run, such as the arrival of a message. A **Plug** supplies behavior at that point. The core checks proposals and commits records. A Plug cannot grant permission or prevent a stop ([0034](../decisions/0034-psyche-proposes-core-commits.md)).

| Package | Folder | Purpose |
| --- | --- | --- |
| `psyche-core` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Built-in Psyche Core, which assembles the engines and provides `psyche` and `psyche-terminal` under SUL 1.0 |
| `psyche-contract` | [`crates/contract/`](../../crates/contract/README.md) | Product declarations including `made_for`, features, agents, world, texts and methods |
| `psyche-outlets` | [`crates/outlets/`](../../crates/outlets/README.md) | Outlet and Plug interfaces, private runs, models, session storage and engine commits |
| `psyche-permission` | [`crates/permission/`](../../crates/permission/README.md) | Checks exact outward acts and user decisions against host policy |

Shared schemas and the module graph live in [`contracts/`](../../contracts/README.md). The [Psyche Terminal guide](../../terminal/README.md) covers the `psyche-terminal` command included with Psyche Core.

## Icarus runtime workspace crates (MIT)

| Package | Folder | Purpose |
| --- | --- | --- |
| `psyche-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Combines the loop, Outlets, journal, permissions and tools |
| `psyche-types` | [`crates/types/`](../../crates/types/README.md) | Shared identities, calls, journal entries, child recovery and model data |
| `psyche-loop` | [`crates/loop/`](../../crates/loop/README.md) | State transitions for run events and host effects |
| `psyche-record` | [`crates/record/`](../../crates/record/README.md) | File-backed session journals, crash recovery and durable approval records |
| `psyche-model` | [`crates/model/`](../../crates/model/README.md) | Journal replay, provider request bytes, stream collection and usage receipts |
| `psyche-children` | [`crates/children/`](../../crates/children/README.md) | Child session lifecycle and recovery |
| `psyche-compact` | [`crates/compact/`](../../crates/compact/README.md) | Context compaction and continuation summaries |
| `psyche-tools` | [`crates/tools/`](../../crates/tools/README.md) | Tool runner and `psyche-worker` helper |
| `psyche-masking` | [`crates/masking/`](../../crates/masking/README.md) | Secret and personal data masking |

## Other engines and adapters

| Package | Folder | Purpose |
| --- | --- | --- |
| `psyche-behavior` | [`crates/behavior/`](../../crates/behavior/README.md) | Pieria instruction and context Plugs |
| `psyche-cognition` | [`crates/cognition/`](../../crates/cognition/README.md) | Moirai memory ledger, worker, ontology and recall |
| `psyche-mind-cli` | [`crates/mind-cli/`](../../crates/mind-cli/README.md) | The `psyche-mind` command for working with a local memory ledger |
| `psyche-recall-pg` | [`crates/recall-pg/`](../../crates/recall-pg/README.md) | PostgreSQL and pgvector recall store for Moirai |
| `psyche-embed` | [`crates/embed/`](../../crates/embed/README.md) | Embedding client for recall indexing |
| `psyche-world` | [`crates/world/`](../../crates/world/README.md) | Cradle simulation and drawing worker |
| `psyche-storage` | [`crates/storage/`](../../crates/storage/README.md) | Mnemosyne storage and recovery |
| `psyche-seat-pg` | [`crates/seat-pg/`](../../crates/seat-pg/README.md) | PostgreSQL session storage and commit Outlets |
| `psyche-method` | [`crates/method/`](../../crates/method/README.md) | Larnax method selection, package review and kit checks |
| `psyche-mock-magpie` | [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | Local HTTP server for deterministic model tests |

## Legacy folders

- `core/`: excluded from `Cargo.toml`; holds unmigrated code from the original product tracked in [not-running-yet.md](not-running-yet.md).
- `crates/cognition/src/memory/`, `crates/cognition/src/application/`, `crates/world/src/world/`, `crates/storage/src/cli/`: uncompiled legacy files kept beside the live crates until migration completes.

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine (Moirai) interprets an agent's permitted observations and owns what they mean to it, including affection, friendship and tastes ([0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.
