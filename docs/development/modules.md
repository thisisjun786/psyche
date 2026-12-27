# Module map

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines. The [Rust workspace](../../Cargo.toml) has 21 packages under `crates/` and one built-in application under `apps/psyche-core/`. The tables below use the package names in today's manifests. The [design map](../DESIGN-MAP.md) records the names planned for the first public release.

## Engines

| Engine | What runs today |
| --- | --- |
| **Icarus** | Runs sessions, model calls, tools, compaction and child sessions. |
| **Pieria** | Compiles product definitions into instructions and supplies context to Icarus. |
| **Moirai** | Records and recalls memories, tracks sources and ranks evidence in `crates/cognition/src/mind/` and `crates/cognition/src/moirai/`. |
| **Cradle** | Runs daily life and drawing through `crates/world/src/life/` and `crates/world/src/draw/`. |
| **Mnemosyne** | Maintains database schemas, migrations, recovery, the bundled PostgreSQL build and large files. |
| **Larnax** | [`crates/method/`](../../crates/method/README.md) holds reviewed workflows, kits, skills and scenarios. Its selection code in `crates/method/src/` is outside the Rust workspace. |
| **RIYA** | [`model-gateway/`](../../model-gateway/README.md) describes the planned gateway. The workspace includes a mock for tests. |

## Core and product contract

The **Core Slot** is the contract a product core implements to connect the engines. An **Outlet** names a point in a run, such as the arrival of a message. A **Plug** supplies behavior at that point. The core checks proposals and commits records. A Plug cannot grant permission or prevent a stop ([0034](../decisions/0034-psyche-proposes-core-commits.md)).

| Package | Folder | Purpose |
| --- | --- | --- |
| `psyche-core` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Built-in Psyche Core, which assembles the engines and provides the `psyche` command under SUL 1.0 |
| `psyche-contract` | [`crates/contract/`](../../crates/contract/README.md) | Product declarations including `made_for`, features, agents, world, texts and methods |
| `psyche-outlets` | [`crates/outlets/`](../../crates/outlets/README.md) | Outlet and Plug interfaces, private runs, models, session storage and engine commits |
| `psyche-permission` | [`crates/permission/`](../../crates/permission/README.md) | Checks exact outward acts and user decisions against host policy |

Shared schemas and the module graph live in [`contracts/`](../../contracts/README.md). [`terminal/`](../../terminal/README.md) describes the planned terminal screen for Psyche Core.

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
| `psyche-mock-magpie` | [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | Local HTTP server for deterministic model tests |

## Legacy folders (inherited from LINA)

- [`agent-runtime/`](../../agent-runtime/README.md): older TypeScript runtime still used by LINA; superseded in Psyche by `crates/runtime/`.
- `core/`: excluded from `Cargo.toml`; holds unmigrated LINA core pieces tracked in [not-running-yet.md](not-running-yet.md).
- `crates/cognition/src/memory/`, `crates/cognition/src/application/`, `crates/world/src/world/`, `crates/storage/src/cli/`: uncompiled legacy files kept beside the live crates until migration completes.

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine (Moirai) interprets an agent's permitted observations and owns what they mean to it, including affection, friendship and tastes ([0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.
