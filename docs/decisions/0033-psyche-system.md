# 0033. Three agent engines run on one runtime, inside the Psyche System

**Accepted, partly built** · [Decision index](README.md) · [Module map](../development/modules.md) · Extended by [0034](0034-psyche-proposes-core-commits.md) and [0036](0036-riya-connects-models.md)

Licence terms superseded by [0038](0038-licence-boundary.md).

## The choice

A person asks an agent to look into a venue. The agent answers in its own voice and hands the search to a worker. It remembers that a similar venue was too loud last year, and it mentions the cafe where it spent the morning in World. Each part of that answer comes from a different engine, and a contributor who wants to change one part must know where it lives.

The engines that make an agent act, think and live form one system, the **Psyche System**. The core stands beside it.

The original decision grouped six engines under `psyche/` in LINA. Psyche now has its own repository. The table shows the engine folders after [0034](0034-psyche-proposes-core-commits.md) renamed storage and methods and [0036](0036-riya-connects-models.md) defined the seventh engine.

| Folder | Alias | What it does |
| --- | --- | --- |
| `agent-runtime/` | Icarus | Runs sessions, model calls and tools |
| `crates/behavior/` | Pieria | Shapes voice, character, roles and delegation |
| `crates/cognition/` | Moirai | Remembers and understands |
| `crates/world/` | Cradle | Moves the world the agents live in |
| `crates/storage/` | Mnemosyne | Keeps and recovers what the core commits |
| `crates/method/` | Larnax | Holds reviewed workflows, kits and skills |
| `model-gateway/` | RIYA | Connects to the model and account the core chose |

Pieria, Moirai and Cradle are the three **agent engines**. They run on Icarus and never import one another.

The core keeps identity, permissions, the record of who is responsible, and proof that work is done. Pieria suggests who should take a piece of work. Only the core [records that someone accepted it](0011-acceptance-moves-responsibility.md).

Folders take their names from their roles. Aliases appear in documentation.

## Alternatives

**Leave ten modules side by side.** Nothing moves. But the folders then hide that three engines share one runtime, and `agents/`, which holds only shared rules and worker instructions, does not look like an engine at all.

**Call the folder `agent-engine`.** It would sit next to `agent-runtime`, which was itself called the engine until its rename. Readers would mix them up. "Behavior" says what sets it apart from cognition and world.

**Use brand names for the folders.** `moirai/` means nothing to someone who opens the repository for the first time.

**Put the three engines inside the Icarus folder.** They run on Icarus but are not parts of it, and Icarus must stay usable without them. The [module graph](../../contracts/module-graph.json) states who may depend on whom.

**Put the core inside the system.** The engines and the records they may not change would then look like equals. When an engine stops, identity, permissions and work must still be there.

## Consequences

After the [move from LINA](https://github.com/lina-system/lina/issues/3052), [Psyche #19](https://github.com/thisisjun786/psyche/issues/19) gave `agents/`, `storage/` and `toolbox/` their role names. The folder changes preserve program and package names, settings and stored data.

The behavior engine holds the shared base instructions. The world engine and model gateway each have only a README. World records remain in `core/src/world/`. Identity stays with the core. The [module map](../development/modules.md) tracks what has moved.

A later change must keep the engines independent of one another, and must keep every commit of facts, permissions and completion in the core. Moirai and Cradle have [their own licence terms](../licenses.md), which follow their files to the new place.
