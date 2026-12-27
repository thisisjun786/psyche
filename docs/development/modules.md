# Module map

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines and a core slot. All live Rust packages live under `crates/`, and each folder takes the crate name without the `psyche-` prefix. The [core](#core-and-product-contract) sits beside the engines and checks what they propose before anything becomes a record ([0034](../decisions/0034-psyche-proposes-core-commits.md)).

## Engines

| Folder | Role | What runs today |
| --- | --- | --- |
| [`crates/runtime/`](../../crates/runtime/README.md) | Runtime (Icarus) | Live Rust runtime orchestrating sessions, outlets, compaction, child sessions, model calls and tools. |
| [`crates/behavior/`](../../crates/behavior/README.md) | Behavior engine (Pieria) | Compiles agent instructions from product definitions and plugs into Icarus. |
| [`crates/cognition/`](../../crates/cognition/README.md) | Cognition engine (Moirai) | Live memory ledger and worker (`crates/cognition/src/mind/`, `crates/cognition/src/moirai/`), ontology, trust ranking and recall, paired with [`crates/recall-pg/`](../../crates/recall-pg/README.md) and [`crates/embed/`](../../crates/embed/README.md). |
| [`crates/world/`](../../crates/world/README.md) | World engine (Cradle) | Live autonomous life and daily drawing worker (`crates/world/src/life/`, `crates/world/src/draw/`). |
| [`crates/storage/`](../../crates/storage/README.md) | Storage engine (Mnemosyne) | Database schemas, migrations, bundled PostgreSQL server build and large-file storage, paired with [`crates/seat-pg/`](../../crates/seat-pg/README.md). |
| [`crates/method/`](../../crates/method/README.md) | Method engine (Larnax) | Reviewed workflows, kits, skills and scenarios. Selection code in `crates/method/src/` is not yet a standalone workspace crate. |
| [`model-gateway/`](../../model-gateway/README.md) | Model gateway (RIYA) | Planned gateway. Tests use [`crates/mock-gateway/`](../../crates/mock-gateway/README.md); live runs connect to Magpie. |

## Core and product contract

| Crate | Purpose |
| --- | --- |
| [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Built-in **Psyche Core** (`psyche` CLI, SUL 1.0) that assembles the engines through the public core slot. |
| [`crates/contract/`](../../crates/contract/README.md) | Product declaration contract (`made_for`, features, agents, world, texts, methods) that any product supplies to a core. |
| [`terminal/`](../../terminal/README.md) | Planned terminal screen for Psyche Core (README only). |
| [`contracts/`](../../contracts/README.md) | Shared cross-module schemas and module graph. |

## Icarus runtime workspace crates (MIT)

| Crate | Purpose |
| --- | --- |
| [`crates/types/`](../../crates/types/README.md) | Shared identities, calls, journal entries, child recovery and model data |
| [`crates/outlets/`](../../crates/outlets/README.md) | Interfaces for plugs, private runs, models, session storage and engine commits |
| [`crates/loop/`](../../crates/loop/README.md) | Pure state transitions for run events and host effects |
| [`crates/permission/`](../../crates/permission/README.md) | Gate checking exact outward acts and person decisions against host policy |
| [`crates/record/`](../../crates/record/README.md) | File-backed session journals, crash recovery and durable approval records |
| [`crates/model/`](../../crates/model/README.md) | Journal replay, provider request bytes, stream collection and usage receipts |
| [`crates/children/`](../../crates/children/README.md) | Child session lifecycle and recovery |
| [`crates/compact/`](../../crates/compact/README.md) | Context compaction and continuation summaries |
| [`crates/tools/`](../../crates/tools/README.md) | Tool runner and `psyche-worker` helper |
| [`crates/masking/`](../../crates/masking/README.md) | Secret and personal data masking |
| [`crates/runtime/`](../../crates/runtime/README.md) | Top-level Rust runtime combining the loop, outlets, journal, permissions and tools |
| [`crates/seat-pg/`](../../crates/seat-pg/README.md) | PostgreSQL-backed seat storage implementing runtime and commit outlets |
| [`crates/recall-pg/`](../../crates/recall-pg/README.md) | PostgreSQL + pgvector recall and embedding store for Moirai |
| [`crates/embed/`](../../crates/embed/README.md) | Embedding client adapter for recall indexing |
| [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | Local mock model gateway for deterministic tests |

## Legacy folders (inherited from LINA)

- [`agent-runtime/`](../../agent-runtime/README.md): older TypeScript runtime still used by LINA; superseded in Psyche by `crates/runtime/`.
- `core/`: excluded from `Cargo.toml`; holds unmigrated LINA core pieces tracked in [not-running-yet.md](not-running-yet.md).
- `crates/cognition/src/memory/`, `crates/cognition/src/application/`, `crates/world/src/world/`, `crates/storage/src/cli/`: uncompiled legacy files kept beside the live crates until migration completes.

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine (Moirai) interprets an agent's permitted observations and owns what they mean to it, including affection, friendship and tastes ([0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.
