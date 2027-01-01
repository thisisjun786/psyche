# 0006. Psyche sets the rules of a core and brings one, and LINA is a product built on them

**Accepted, partly built** · [Decision index](README.md) · Extends [0005](0005-psyche-proposes-core-commits.md)

Licence terms superseded by [0009](0009-agpl-dual-license-and-cla.md). Partially superseded by [0011](0011-one-hub-many-workers.md): joining several computers, the scheduler clock and the messenger contract now belong to Psyche. The rows and sentences below that give them to LINA no longer apply. Amended by [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md): Clotho, the engine called Cradle below, runs shared rooms where agents work together. The product still owns the goal, who takes part, who is accountable and whether the result is accepted. The core slot and the runtime Icarus belong to the kernel, Pieria. Amended by [0013](0013-twelve-modules-three-axes-four-layers.md): the engines are now twelve modules, and Daedalus, the third module of the kernel, tracks the steps of a goal for the core. The core still decides what a goal means, who answers for it and whether it is accepted.

## The choice

A developer wants an agent for a repair shop. It should remember customers, follow the shop's own steps and ask before it orders a part. It needs none of LINA's nine agents, their goals or their apps. How much of LINA can they start from?

Everything that makes one agent able. **Psyche is the base for any agent service. LINA is one product built on it.** One question decides where a thing belongs: would another product need it unchanged? Then it is Psyche's.

| Psyche | A product, such as LINA |
| --- | --- |
| The [twelve modules](0013-twelve-modules-three-axes-four-layers.md#the-names), with a small default world | Who the agents are, their domains and the setting of their World |
| A session: its record, and picking it up again | What a session is for, and what a goal means, its priority, who answers for it and whether it is accepted |
| The place where permission is asked, and default rules | What is allowed, and by whom |
| Keeping one person's data apart from another's | Accounts and sign-in |
| The contract for handing work over and getting it back, and the ledger, dependencies, step states and evidence of work in steps (Daedalus) | Who gets which work, and when |
| Holding commands in on one computer, and joining several ([0011](0011-one-hub-many-workers.md)) | Which computers take part |
| The rules of a core, Psyche Core and the terminal | A core of its own, apps, installation and brand |

Psyche makes one agent able. LINA makes agents organized. Two agents who meet in World are living, and that is Psyche's. Two agents who share a goal are working, and that is LINA's.

**The core is a place with published rules, and each product attaches the core that suits it.** Psyche brings one, Psyche Core: a small core with every part attached in its default form. It shows what Psyche can do, and it uses only what every other core can use. A product can start from it and change what it needs, build a core of its own from the same parts, or attach any other core that keeps the rules. LINA has a core of its own, LINA Core.

The rules give every core five duties:

1. **Define** which agents exist and whose word counts.
2. **Provide** the models, tools and material an agent may use.
3. **Permit** or refuse an act that needs a decision.
4. **Commit** a result as a record after checking it.
5. **Stop** any run at once.

**A product attaches its own way of working at outlets.** An outlet is a named moment in an agent's life with an exact contract: before an act, when a session opens, when a child session ends, when a day begins. What a product attaches there is a plug. Memory, feelings and World are plugs too, so one can be exchanged without a change to the others. Every contract comes with a public test that any plug can be run against.

**Safety is not a plug.** With nothing attached, these still hold:

- An act that needs a decision and has none is refused, at the place where it would run.
- Stop ends the work a core holds, and a result that arrives later is not committed. Work that a product has detached is shown as stopping until its end is confirmed.
- Every session names its product, its person and its agent. Without a name it does not open.
- An outside act is noted before it starts. If its outcome is unknown after a crash, it is checked, and it is not repeated without asking.

**LINA is not a special case.** It uses the same contracts as any product. When LINA needs something Psyche lacks, the shared part changes for every product, or the contract gains a setting that every product can use. A stricter need becomes an opt-in setting and never tightens a shared default ([0010](0010-protect-the-act-not-the-tool.md)).

**Psyche also runs by itself, in a terminal**, on Psyche Core. It starts with an agent that has a life and feelings of its own, in a small world that is not LINA's. A person can turn either off, and work goes on as before.

## Alternatives

**Give Psyche only the engines and let every product write its core.** Every developer would then write asking, recording and stopping again before the first agent could work.

**Give Psyche goals, conversations and messengers too.** A product would get more for free. But these are LINA's way of organizing work. ([0011](0011-one-hub-many-workers.md) and [0013](0013-twelve-modules-three-axes-four-layers.md#who-closes-a-goal) later moved the shared parts of this to Psyche: transport for messages, and the ledger of steps. The meaning and the acceptance of a goal stay with the core.) Another product would have to carry them, and each change to them would need a release of Psyche.

**Make permission and stop plugs like the rest.** The rules would be shorter. A product that forgot one would then run without it.

**Turn today's core into Psyche Core.** Nothing would be written twice. But conversations, goals and nodes run through that code, and every contract would first be bent around them.

**Keep Psyche as the inside of LINA.** Nothing has to be separated. Every other use would then have to remove LINA first.

**Run LINA on Psyche Core.** There would be one core to keep. LINA could then decide only what that core lets a product set.

## Consequences

Psyche Core is written new and small. The parts of today's core that have proved themselves, such as permission, records, masking and backup, are taken out of it as libraries. Today's core stays with LINA and receives only repairs. LINA Core is built on Psyche when LINA is connected. Until then those parts exist twice, and some repairs are made twice.

Parts that Psyche takes still know LINA today. Searching memory also reads goals and to-dos. World is told whether a turn belongs to a goal. Asking whether two records are the same person needs LINA's cards. A person without a name counts as the owner. Each of these has to be cut before the part can serve another product.

Psyche keeps one PostgreSQL and one backup. A product defines its own tables and registers them with Mnemosyne. Mnemosyne will run either on a PostgreSQL that Psyche ships or on one that already runs elsewhere. The terminal takes the first, so a person installs no database.

The node moved to Psyche with [0011](0011-one-hub-many-workers.md) and is now Phoebe. Psyche alone still does its work on one computer and never waits for another.

Psyche gets a repository of its own in the owner's personal account, and is finished there ahead of LINA `0.1.0`. The code moves with its history, and the repository becomes public at that time. Until then the work stays in this repository, which remains LINA's afterwards. Its name, its releases and the address an installed LINA upgrades from do not change. Nothing in Psyche may depend on LINA. LINA takes one fixed version of Psyche and is tested with it.

The licence of Moirai and Cradle has to [allow their use as part of Psyche](https://github.com/lina-system/lina/issues/3088) before the repository becomes public.

The rules stay unstable until a second core has been tried with them.

A later change must not put a product's way of organizing work into Psyche, must not make a safety rule something a product can leave out, and must not give Psyche Core a way in that other cores lack.
