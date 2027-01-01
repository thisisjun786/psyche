# 0005. Psyche proposes, the core commits, and foundation engines keep what lasts

**Accepted, partly built** · [Decision index](README.md) · Extended by [0006](0006-lina-is-built-on-psyche.md) · Amended by [0013](0013-twelve-modules-three-axes-four-layers.md)

Partially superseded by [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md):

- Affection, friendship, moods and an agent's own tastes belong to Lachesis. Atropos keeps memory and the factual history of a relationship.
- Clotho marks each space `real` or `fiction` when it is created. Only events of a fictional space are fiction.

The sentences below that say otherwise describe today's code until 0012 is built. They also keep the [old names](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names): Pieria for Lachesis, Moirai for Atropos and Cradle for Clotho. The agent engines are now called Moirai, the foundation engines Gaia, and the kernel that holds the Core Slot, Icarus and Daedalus Pieria.

Amended by [0013](0013-twelve-modules-three-axes-four-layers.md): the seven engines are now twelve modules. Larnax is called Themis and RIYA is called Rhea. Storage also keeps three stores of originals. The rule that the foundation engines decide without a model stands, and it covers every module of Gaia.

## The choice

A person asks what changed in a new contract. The agent compares the two versions but misses an appendix, and the person points it out. Next month a third version arrives. For the answer to be better, something must have kept both contracts, noticed why the appendix was missed, and changed the method that is used next time. Those are three jobs, and none of them may declare the work done.

**Psyche proposes. The core commits.**

1. The core wakes an engine and hands it only the material and permissions it may use.
2. The engine thinks or acts within them and returns its result to the core.
3. Only what the core has checked becomes a record. When an engine stops, identity, permissions, records and unfinished work are still there, even where the product stops until the engine is back.

This record counted seven engines. [0013](0013-twelve-modules-three-axes-four-layers.md#the-names) lists the twelve modules of today. The runtime (`crates/runtime/`) is called Icarus. The other six engines of this record form two groups.

| | Agent engines | Foundation engines |
| --- | --- | --- |
| Engines | Behavior (Pieria), cognition (Moirai), world (Cradle) | Storage (Mnemosyne), methods (Themis, was Larnax), models (Rhea, was RIYA) |
| What they give | What differs between agents: behavior, understanding, a life | What all agents stand on: records, methods and the connection to models |
| How they decide | With a model, on Icarus | By fixed rules, without a model |

**The storage engine (Mnemosyne)** lives in `crates/storage/`. It keeps the database, the Forge and large files as one record, finds what is missing or damaged, and restores all three to the same moment. It keeps originals for as long as possible ([0001](0001-forget-originals-keep-later-understanding.md)). Mnemosyne knows whether a record is intact. Moirai knows what it means.

**The method engine (Themis, was Larnax)** lives in `crates/method/`. It finds the method that fits a request, puts the parts together, fixes their versions for the run, and tests a method before it is used again. The workflows, kits and skills are its material. Themis never grants a permission, runs a tool or decides that work is done.

**Rhea, which was RIYA, runs models.** It carries each call to the model and account the core chose and returns the result as material. It never decides anything with a model itself. It lives in `crates/model/`, and its guide is [model-gateway/README.md](../../model-gateway/README.md).

**What happened belongs to Cradle, and what it means to an agent belongs to Moirai.** Each engine decides its part. The core checks and commits both, and keeps no second copy of a World event among its work records. Two agents meet in a cafe: that is Cradle's. They grew closer: that is Moirai's. Affection for the person, friendship between agents, moods and tastes are therefore all Moirai's.

A World event is an original record. It is a fact inside World, nobody rewrites it to suit a later story, and it is backed up like any other original. It proves nothing about the real world and creates no promise or permission there. Deleting a message later does not undo what already happened in World. The engine may understand it differently the next time it thinks.

## Alternatives

**Treat storage and the library as folders of files.** That is how they look today. But the work of restoring a record or testing a method then has no owner, and it spreads through the core.

**Give affection to the world engine.** Feelings would sit beside the events that cause them. But an agent's closeness to a real person is not fiction, and switching World off must not end it.

**Let an engine write its own records.** There would be one step fewer. Each engine would then need its own checks for permission and provenance, and a fault in one could change what the person relies on.

**Call World events derived data.** Everything that is not a real fact could then be rebuilt. But a day that an agent lived cannot be computed again.

## Consequences

After the [move from LINA](https://github.com/lina-system/lina/issues/3052), the old `storage` folder became `crates/storage/` and `toolbox` became `crates/method/`. The folder changes leave package names and stored data alone.

Backup, restore and deletion live in `crates/storage/`, and method selection lives in `crates/method/`, following [0006](0006-lina-is-built-on-psyche.md). Checks of permission and completion stay in the core.

Themis does not yet test everything it hands out: a skill that an agent writes is [active at once](https://github.com/lina-system/lina/issues/2606). Official methods still change only through a reviewed release, whatever an agent learns.

Affection, friendship and tastes moved from the world code to the memory code ([issue 3069](https://github.com/lina-system/lina/issues/3069)).

A later change must keep a model's judgment out of the foundation engines, and must keep the commit of every record in the core.
