# Module names

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines. `crates/` holds only code that compiles on its own or that core compiles, and each folder takes the crate name without the `psyche-` prefix. The names in parentheses are aliases used in prose. The [core](#core-and-terminal) sits beside the engines and checks what they propose before it becomes a record.

| Folder | Role | What is here today |
| --- | --- | --- |
| [`agent-runtime/`](../../agent-runtime/) | Runtime (Icarus) | Sessions, model calls and tools. The runtime builds here. Its [checks run by hand](not-running-yet.md). |
| [`crates/behavior/`](../../crates/behavior/) | Behavior engine (Pieria) | A product supplies its own agents and worker roles. [LINA's base texts](../../crates/behavior/base/) retain their original order. |
| [`crates/cognition/`](../../crates/cognition/) | Cognition engine (Moirai) | Ontology, trust ranking and recall. Database-backed interpretation lives in `crates/cognition/src/memory/` outside the crate module list. |
| [`crates/world/`](../../crates/world/) | World engine (Cradle) | `crates/world/src/world` holds the simulation. `core/src/world` keeps identity access when simulation is off. |
| [`crates/storage/`](../../crates/storage/) | Storage engine (Mnemosyne) | Database schemas, migrations and the [PostgreSQL build](../../crates/storage/postgres/server/README.md) under `crates/storage/postgres/`, the store and large files under `crates/storage/src/`. The backup and restore code in `crates/storage/src/cli/` still depends on core. |
| [`crates/method/`](../../crates/method/) | Method engine (Larnax) | Reviewed workflows, kits, skills and scenarios. The selection and pinning modules in `crates/method/src/` still depend on core. |
| [`model-gateway/`](../../model-gateway/) | Model gateway (RIYA) | README only. The current gateway is external (Magpie). |

The behavior, cognition and world engines run on the runtime. The storage engine, method engine and model gateway serve all agents by fixed rules. [Decision 0034](../decisions/0034-psyche-proposes-core-commits.md) explains who owns each record.

## Rust run loop

The [Rust workspace](../../Cargo.toml) contains the parts of a run loop.
These libraries are separate from the runtime in `agent-runtime/`. A host
must drive the loop, supply policy and connect storage, model transport and
tools. There is no standalone runner in these six crates.

| Crate | Start here to change |
| --- | --- |
| [psyche-types](../../crates/types/README.md) | Shared identities, calls, journal entries, child recovery and model data |
| [psyche-loop](../../crates/loop/README.md) | How an event changes run state and which effects the host performs next |
| [psyche-outlets](../../crates/outlets/README.md) | Interfaces for plugs, private runs, models, session storage and engine commits |
| [psyche-model](../../crates/model/README.md) | Journal replay, provider request bytes, stream collection and usage receipts |
| [psyche-permission](../../crates/permission/README.md) | How the gate checks an exact call and a person's answer against host policy |
| [psyche-record](../../crates/record/README.md) | File-backed session journals, recovery and the durable record of an approved call |

For example, a tool call in a completed model answer still needs a permission
decision. The host passes the gate's `Allowed` value to `Session::begin`.
Only after the journal records the start does the host receive a `Begun`
value to pass to the tool runner.

## Core and terminal

[`core/`](../../core/) holds parts of LINA's core, including permissions, memory, World records and backup. The default Psyche Core is still to be built. [Any core](../decisions/0035-lina-is-built-on-psyche.md) must define the agents, supply resources, decide permissions, check and commit results, and stop runs.

[`terminal/`](../../terminal/) is the screen for Psyche Core. It has a README only. It will display the session and pass input to the core.

[`contracts/`](../../contracts/) holds shared contracts. Product apps, services and the way LINA organizes conversations, goals and workers belong to LINA.

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine interprets an agent’s permitted observations and owns what they mean to it, including affection, friendship and tastes ([record 0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage preserves the resulting data. Stopping simulation leaves identity and work available.

## Compatibility and history

The [folder rename](https://github.com/thisisjun786/psyche/issues/19) changed
the names agents, storage and toolbox to `crates/behavior/`, `crates/storage/`
and `crates/method/`. Earlier decisions and migrations retain historical names.
See the [runtime guide](../../agent-runtime/AGENTS.md) for compatibility rules.
