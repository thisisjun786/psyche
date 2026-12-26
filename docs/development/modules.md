# Module names

[Psyche](../../README.md) · [Development](README.md)

Psyche has seven engines. Each folder at the repository root names its role. The names in parentheses are aliases used in prose. The [core](#core-and-terminal) sits beside the engines and checks what they propose before it becomes a record.

| Folder | Role | What is here today |
| --- | --- | --- |
| [`agent-runtime/`](../../agent-runtime/) | Runtime (Icarus) | Sessions, model calls and tools. The runtime builds here. Its [checks run by hand](not-running-yet.md). |
| [`behavior-engine/`](../../behavior-engine/) | Behavior engine (Pieria) | Shared instructions in `prompts/base/`. A product supplies its own agents and worker roles. |
| [`cognition-engine/`](../../cognition-engine/) | Cognition engine (Moirai) | Ontology, trust ranking and recall. Database access, relationships and tastes still live in `core/src/memory/`. |
| [`world-engine/`](../../world-engine/) | World engine (Cradle) | `world-engine/src/world` holds the simulation. `core/src/world` keeps identity access when simulation is off. |
| [`storage-engine/`](../../storage-engine/) | Storage engine (Mnemosyne) | Database schemas, migrations and the [PostgreSQL build](../../storage-engine/postgres/server/README.md) under `postgres/`, the store and large files under `src/`. The backup and restore code in `src/cli/` still depends on core. |
| [`method-engine/`](../../method-engine/) | Method engine (Larnax) | Reviewed workflows, kits, skills and scenarios. The selection and pinning modules in `src/` still depend on core. |
| [`model-gateway/`](../../model-gateway/) | Model gateway (RIYA) | README only. The current gateway is external (Magpie). |

The behavior, cognition and world engines run on the runtime. The storage engine, method engine and model gateway serve all agents by fixed rules. [Decision 0034](../decisions/0034-psyche-proposes-core-commits.md) explains who owns each record.

## Core and terminal

[`core/`](../../core/) holds parts of LINA's core, including permissions, memory, World records and backup. The default Psyche Core is still to be built. [Any core](../decisions/0035-lina-is-built-on-psyche.md) must define the agents, supply resources, decide permissions, check and commit results, and stop runs.

[`terminal/`](../../terminal/) is the screen for Psyche Core. It has a README only. It will display the session and pass input to the core.

[`contracts/`](../../contracts/) holds shared contracts. Product apps, services and the way LINA organizes conversations, goals and workers belong to LINA.

## Record ownership

A shared event belongs to the world engine (Cradle). The cognition engine interprets an agent’s permitted observations and owns what they mean to it, including affection, friendship and tastes ([record 0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage preserves the resulting data. Stopping simulation leaves identity and work available.

## Compatibility and history

The [folder rename](https://github.com/thisisjun786/psyche/issues/19) changed `agents/` to `behavior-engine/`, `storage/` to `storage-engine/` and `toolbox/` to `method-engine/`. Earlier decisions and migrations retain historical names. Package names such as `lina-storage` and `lina-cognition`, tool identifiers, environment variables and stored data are unchanged by the move.

The following notes record the earlier rename in LINA.

- **The tool `lina-engine`.** Runs, settings (`worker.runners`), node reports and kit manifests store the tool identifier `lina-engine`. Its program is `lina-agent-runtime`. A node whose `PATH` has no `lina-agent-runtime` runs
  `lina-engine`, the program's name before the rename ([nodes.md](../core/nodes.md#worker-engine-protocol)).
- **State and variables from before the rename.** The runtime moves `state/lina-engine` to `state/lina-agent-runtime`,
  and reads `LINA_ENGINE_HOME` and `LINA_ENGINE_NATIVES_DIR` when the current names are unset. The core and nodes pass
  both names ([engine.md](../core/engine.md#engine-state)).
- **`lina-core`** names the server crate and binary only. The native apps' platform-free crate is `lina-native-client`.
- **Names of vendors, the add-on and history.** LINA's own Rust crates under `agent-runtime/crates` are named
  `lina-agent-runtime-<role>`. The vendored crates under `agent-runtime/crates/vendor` keep their upstream names, and the
  native add-on keeps its ABI names. The `~/.omp` data and cache roots and the `OMP_*` and `PI_*` variables stay
  ([agent-runtime/AGENTS.md](../../agent-runtime/AGENTS.md)). `CHANGELOG.md`, `docs/releases/`, applied migrations and
  `scripts/rename-engine.mjs` keep the names they recorded.
