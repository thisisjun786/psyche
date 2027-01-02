# 0012. Atropos knows, Lachesis acts, Clotho is the living field, and one ledger keeps all three

**Final and locked, partly built** · 2027-01-01, Clotho extended 2027-01-02 · [Decision index](README.md) · Partially supersedes [0005](0005-psyche-proposes-core-commits.md) and amends [0006](0006-lina-is-built-on-psyche.md) · Amended by [0013](0013-twelve-modules-three-axes-four-layers.md)

**Brand v1.2 in [0013](0013-twelve-modules-three-axes-four-layers.md) replaces the axes and module names below.** Gaia grows to six modules, Larnax is called Themis and RIYA is called Rhea. Pieria gains Daedalus. The boundaries between Atropos, Lachesis and Clotho, and the one ledger, stand as written here. The zone for daily life, once called the living zone, is the life zone.

The architecture and the names of Psyche System Brand v1.1 were both settled here. [What is built](#what-is-built) says how far the code has come.

## The names

Psyche has three axes. This is how v1.1 filled them. It called the first one `HOST`, which v1.2 renamed.

| Axis | What it holds |
| --- | --- |
| **`PIERIA · KERNEL`** | The replaceable **`CORE SLOT`**, filled by Psyche Core unless a product brings its own, and the shared agent runtime **`ICARUS`**: session loop, tool execution and background workers. Also the contracts, the safety baseline and the scheduler clock. The hub for several servers and connections to messengers were here too and are now Phoebe and Tethys in Gaia |
| **`MOIRAI · AGENT ENGINES`** | **`CLOTHO`**, **`LACHESIS`** and **`ATROPOS`**, which run on the Icarus runtime |
| **`GAIA · FOUNDATION ENGINES`** | **`MNEMOSYNE`** for storage, **`LARNAX`** for methods, now Themis, and **`RIYA`**, the model gateway, now Rhea |

Three engines change their names, and two of the old names move up to an axis.

| Old name | v1.1 name | What it is | Code today | Rebuildable schema |
| --- | --- | --- | --- | --- |
| Cradle | **Clotho** | World and multi-space engine | `crates/world/` | `psyche_clotho` |
| Pieria | **Lachesis** | Behavior, judgment and persona engine | `crates/behavior/` | `psyche_lachesis` |
| Moirai | **Atropos** | Memory and cognition engine | `crates/cognition/` | `psyche_atropos`, today `psyche_recall` |

| Name | Until v1.1 | From v1.1 |
| --- | --- | --- |
| **Pieria** | The behavior engine | The host layer, called the kernel from v1.2 |
| **Moirai** | The memory and cognition engine | The bundle of the three agent engines |
| **Gaia** | Not used | The bundle of the foundation engines, three then and six from v1.2 |

Icarus, Mnemosyne, Core Slot and Psyche Core keep their names. Larnax and RIYA kept theirs until v1.2. Package names such as `psys-behavior` describe a role, so this map leaves them alone.

The old names leave commands, settings, modules and stored records before `0.0.1`, with no compatibility code ([0013](0013-twelve-modules-three-axes-four-layers.md#the-names)). Until that change is merged, an identifier `cradle`, `pieria` or `moirai` in code means the engine in the first table. Migrations that have already run and records before this one keep the old names.

## The choice

A person tells a companion that work has worn them out. The next day the companion should know why, sound a little gentler and still deliver the report on time. A coding agent on the same engines should learn "write commits in English", and may come to prefer small, tested changes. Which engine holds what?

| Agent engine | The question it answers | What it owns |
| --- | --- | --- |
| Atropos | What do I know? | Facts, past experience and the exact words, what other people like, the factual history of a relationship, when something was true, its source, corrections and what was forgotten |
| Lachesis | How do I judge and act now? | Rules and habits, when to speak or stay silent, reporting and tone, persona, its own tastes and growth, mood, forms of address and closeness to each counterpart, person or agent. A Core picks which of these it turns on |
| Clotho | What happens around me, and what if? | The living field: a domain zone where agents watch and weigh real material, a life zone for daily life, rooms that try out a supposition, and the events in all of them |

Atropos holds no mood, closeness, taste of the agent itself or command about conduct. **Lachesis is the only voice and one person throughout**: a single persona, mood and growth runs through conversation, the domain zone, the life zone and notifications. The Core still commits every record ([0005](0005-psyche-proposes-core-commits.md)).

**Core** is the word for whatever attaches the engines, whether Psyche Core or a product's own.

## What a Core declares

1. **Required and optional engines.** If a required engine is missing or cannot recover, the run stops at once, with no reduced mode. This is settled when the Core is assembled, not switched while it runs. The only exception is the switch for a virtual world, and turning it off leaves work, memory and identity as they were.
2. **Initial settings of each agent:** name, personality, base tone and first preferences. They are a starting point and are never locked against growth.
3. **Which parts of behavior are on.** A Core picks any combination of three:
   - rules and the judgment of when to step in
   - the agent's own preferences, perspective and growth
   - mood, closeness and relationships

   No kind of product decides this in advance. A coding agent may have preferences, a point of view and familiarity with its teammates.
4. **The rhythm of reaching out first.** By default an engine speaks first only for a promise, a deadline or a clear mistake, and stays silent when unsure. Each Core sets its own check-ins and greetings. News from a domain follows [its own queue](#alerts-from-a-domain).
5. **Its spaces,** each with the settings [below](#clotho-is-one-living-field), the [links](#links-between-spaces) between them, whether each keeps running with no conversation open, and any limit on tokens, calls or cost.

The Core also approves an outward act once, stops work at once, judges completion and carries what one engine reads from another.

Two shared parts serve every Core:

- **The scheduler only measures time.** A direct schedule is delivered as it is, and a spoken promise is [kept by its kind](#two-kinds-of-spoken-promise). A tick for a space goes to Clotho. A tick for a greeting or check-in goes to Lachesis, which judges whether to speak.
- **Message delivery only transports,** and its receipts keep a message from going out twice. Psyche has no mute setting of its own. Silence belongs to the device or the messenger.

### Two kinds of spoken promise

What an agent promises for a clear time is booked as one of two kinds. Neither waits for a judgment when it is due.

- **A reminder**, such as "I'll remind you at 3", is delivered as it is. No model is called.
- **An action promise**, such as "I'll check the build in a minute and tell you", starts a turn of the agent when it is due. The agent does the work, looks at the result and reports it. A promise that only repeats its own sentence then is not kept.

The turn uses the same clock and the same ledger of deliveries as a reminder. It has the permissions of the conversation it runs in and no more, because a promise grants nothing. It starts once. If the program ends before the turn does, what the conversation recorded decides, and an unknown outcome is told to the person and never repeated by itself ([0004](0004-check-before-retry.md), [0010](0010-protect-the-act-not-the-tool.md)).

It runs in the conversation that made the promise. If that one is closed, one thing decides: whether a messenger that is always on, such as Telegram, is connected. If so, the promise is kept there at once. If not, it is kept when the next conversation opens.

### Alerts from a domain

What the domain zone finds worth telling goes into one queue. Lachesis and System One, its fast judge, decide whether to speak now, later, in a bundle or not at all. They weigh how important it is, what the person is doing and the rhythm the person has set in plain words, such as "once in the morning is enough", and they learn that rhythm. No fixed classes such as urgent, periodic and silent are coded in. A direct schedule or a promise of either kind skips this judgment.

## Feeling never reaches work

Mood and closeness show only in how an agent speaks, never as a number on a screen. They cannot change a judgment about work, a promise, a task rule, quality or a deadline, whichever parts a Core turns on. A friendly way of speaking still carries over into shared work. Only the standards for judgment, quality and deadlines stay cool. Lachesis therefore returns two types, `Rules` and `Voice`, and whatever judges work never accepts `Voice`. An agent's own preferences and perspective are different: they may help its work.

## Clotho is one living field

An agent does not step out of a village to go to work. It lives in one field with two zones, and the same person walks through both.

| Zone | `Reality` | What happens there |
| --- | --- | --- |
| **Domain zone**, the workroom | `Real` | Agents quietly watch the material of their field for change, gather what they find on a temporary board and promote what is worth keeping to Atropos, the brain |
| **Life zone**, daily life | `Fiction` | Ordinary days, meetings and events. The village is its first theme |

Between them stand rooms for a supposition, such as "what if we drop this table?". They are `Hypothetical`: what happens there is neither real nor part of anyone's life.

Clotho is a thin kernel under all of these, and **it runs no space of its own**. It is an empty studio. The Core alone decides which spaces exist, how many, and how they are linked. Psyche Core is one Core among others: the spaces it opens are its own choice, kept in the [design map](../../.design-map/map.json), and no other product inherits them.

- **Each space has its own settings:** its reality, one of `Real`, `Hypothetical` and `Fiction`, fixed when it is created, a protocol, its own switch, a setting for what follows a deletion and a policy for missed time. Turning daily life off leaves the domain zone running.
- **The Core says what runs in the background.** For each space it declares whether the space keeps running with no conversation open or only beside one. A limit on tokens, calls or cost is also the Core's to set. Clotho brings none ([0010](0010-protect-the-act-not-the-tool.md#no-built-in-limits-on-spending-options-or-time)).
- **A deletion does not rewind a space.** An event in the life zone stays and names its influences only as `basis`. In the domain zone, the model tidies up what came from a deleted source when the conversation calls for it ([0001](0001-forget-originals-keep-later-understanding.md)).
- **Four protocols:** `observe` calls no model while nothing changes, and a change in a real space gets one cheap call that says what it is about, `blind_round` collects independent opinions and compares their evidence, `turns` runs a dialogue, and `draft_critique_revise` lets each author revise a private draft after critique.
- **Clotho has no persona of its own.** A scene reads Lachesis and Atropos once at its start and updates them once at its end. Mood, growth and closeness to each person and agent go on from there.
- **Agreement in a space is a proposal.** Icarus runs tools, Daedalus tracks the steps of the work, Themis holds fixed verification procedures, the shared scheduler keeps time, and the Core owns what a goal means, permission and final approval.

### From the domain zone to the brain

- **The outside original is the source.** A promoted memory names the original material itself in `made_from`, with its address and version, never Clotho's digest of it. The board appears only as `basis`. An answer can therefore lead back to the material itself.
- **A change is not a deletion.** When the original changes, the earlier content keeps the time in which it held and the new content is added. When a person says "Forget this", the model deletes what they mean with plain tools, on the board and in memory.
- **Watching runs in the background in two tiers.** A fast, low-cost background model, such as CoralBricks Value, does the everyday watching and sorting. Deep research runs as a delayed batch, such as a Flex tier.

### An agent's world is treated as real

The agent's mood and everyday experience from real conversation carry into the life zone, and what happened there comes up in casual talk without being asked for. **The engine blocks nothing on this way by default, and no list of words decides what may cross** ([0010](0010-protect-the-act-not-the-tool.md#no-word-list-decides-what-a-sentence-means)). A core that wants to keep something out, such as work details, declares it.

An event of the life zone is never raised during focused work, is never a reason to notify a person, and never touches a judgment about work, its quality or its deadline. It keeps its `fiction` mark, so it cannot be recalled as a fact about work.

### Review rooms, drafts and suppositions

Watching, trying out and living are three parts of one engine. The middle one is what a scheduled summary cannot do: a **review room** weighs a question from several sides, a **workshop** takes private drafts through critique, and a **what-if room** plays out a supposition.

- **The members must differ.** They hold different evidence or drafts, or run on different models. One model in several roles over the same evidence stays ruled out, because its agreement proves nothing.
- **A room opens for a reason:** the person asks for it, or System One finds a question worth one. A request starts at once. Nobody is asked to confirm a room that System One opens, because it is not an outward act.
- **The conversation never waits.** The answer goes out first, and the room works in the background. Its conclusion is a proposal in the [queue of news](#alerts-from-a-domain), where Lachesis decides when to tell it.

This replaces the stop that this record had put on advisory rooms on 2027-01-01. The retest on ten cases, which once decided whether the kernel may grow, stays cancelled, and `psyche advise` stays as it is.

### A fast judge in front, a writing model behind

System One, by default the small judgment model Jev, stands at the door, and a writing model works only on what it lets through. System One

1. finds in conversations and watched material what deserves a review or a what-if room, and opens it
2. drops noise from what was watched
3. chooses the next speaker in a room, ends it early once the members agree, and decides whether the conclusion goes to Lachesis
4. makes the first cut among pictures and other candidates.

It approves nothing and states no fact. If it cannot answer, conversation goes on as usual and a room that the person asked for still opens.

### Links between spaces

A link is declared by the Core and runs one way. It hands over the original with its version, never a digest, and one cause passes each link once, so links form no circle. Spaces do not call each other, and **Atropos is no message bus**: what wakes a room comes from a link, not from a promoted memory.

`Real` may feed `Real` and `Hypothetical`. `Hypothetical` gives back only proposals and questions that carry its label. `Fiction` feeds neither.

### Four walls against contamination

1. **The conversation.** A space never writes into an open conversation. It leaves a mark, and the conversation reads the short conclusion when it is relevant.
2. **The source.** An address alone does not make something real, because an agent's own guess in a conversation has one too. Before anything becomes a fact in Atropos, four things are checked: the kind of source, who wrote it, its reality and its version. Nothing `Hypothetical` or `Fiction` ever becomes a fact about the real world, and the label stays on everything derived from it.
3. **The echo.** Opinions that rest on the same original count as one piece of evidence, however many members hold them.
4. **The branch.** An experiment runs on a branch of its own. One that was stopped or failed stays out of recall, news, persona and memory, also when its answer arrives late. Its record and receipts are kept.

### Who goes first

One order holds for every model call, across all spaces:

| Rank | Work |
| --- | --- |
| P0 | The person's conversation, their coding work and the tools they wait for |
| P1 | A review or experiment that the person asked for |
| P2 | A pressing change in the real world |
| P3 | Everyday gathering, rooms that opened by themselves and deep research |
| P4 | Daily life in fiction |

The Core gives each piece of work its rank. Icarus keeps the one queue: when P0 arrives, background calls in its way stop at once and resume from their last committed step. Work that somebody waits for takes over the rank of whoever waits. Work that never left the queue has not been tried, so waiting uses up no attempt. A batch that a provider has already accepted is followed up, not assumed cancelled ([0004](0004-check-before-retry.md)).

## One ledger, three views

`psyche_seat` stays the only canonical ledger. The [stores of originals](0013-twelve-modules-three-axes-four-layers.md#in-kept-used) stand beside it. Each engine gets its own schema that can be dropped and rebuilt from it: `psyche_atropos`, `psyche_lachesis` and `psyche_clotho`.

- No SQL joins these three schemas. One `PROJECTIONS` list names them, so backup skips them and restore rebuilds them. A file-based seat keeps the same views in memory.
- **Read freely, decide in your own domain.** Through the Core, an engine may read another's conclusions as hints when it judges. It writes only its own domain, and marks the hint as `basis`, never as `made_from`, so no cycle of derivation can form.
- **An approved rule is its own record** with its text, scope and version. It does not vanish when the correction that prompted it is deleted.
- **Mood and closeness are stored as changes** with the version of the decay rule, and computed when read. Clotho's initial setting, `life_setting`, is in the ledger too.
- **An outward promise is delivered through `Ledger::dispatch`**, whose receipts survive a restore. An older backup cannot send it twice.

Ownership has four scopes:

| Record | Scope |
| --- | --- |
| Conversation and tone | Product, user, agent |
| Work rules | Product, user, project, in one stream the project's agents share |
| How often to reach out first | Product, user |
| Closeness and address | Product, user, observer, target, including agent to agent |

## How rules behave

1. A taste stays in Atropos. When it keeps coming back, Lachesis asks once whether to make it a rule.
2. Conversation and tone rules hold in every project. Work rules hold in their project, and so does an unclear one.
3. Tone, address and relationship rules belong to one agent. Agents in a project share its work rules. An unclear rule stays with one agent.
4. The initial persona is a starting point and is never locked against growth. A clear request applies at once. Only an ambiguous conflict between rules is asked about, once.
5. As an agent and a person grow close, warmth comes first. Before moving to casual speech or a closer form of address, the agent checks lightly in conversation. Nothing in the system locks this: an easygoing agent may shift by itself, and the person can correct it in plain words.
6. A spoken promise with a clear time is scheduled by itself and is easy to cancel. Lachesis never holds back a direct schedule or a promised report.
7. "Forget this" gets no cascade engine. The model has plain tools for messages, memory, mood and closeness, and tidies up with judgment ([0001](0001-forget-originals-keep-later-understanding.md)).

## Alternatives

**Leave mood and closeness in Atropos.** Nothing would move. But Atropos would mix what it knows with how the agent feels, and Lachesis would be a thin shell.

**Keep Clotho for fiction only.** It would stay simple. Every product whose agents follow a field of work would then build its own watching and gathering.

**Give Clotho a default set of spaces.** It would do something at once. Every product would then inherit rooms and costs it never chose.

**Mark a supposition as fiction.** Two realities would be enough. But fiction tells the person nothing, and the result of a what-if is made to be told.

**Wait for the person before opening a room.** It would cost the least. People forget that the room exists just when a decision needs it, and a fast judge in the background is cheap.

**Split Clotho into a village and a competing advisory room.** Each part would have a clear purpose. But the agent would be one person in the village and another at work, and a debate that starts only when asked notices nothing in between.

**Name Clotho's digest as the source of a promoted memory.** It is at hand and short. An answer could then show only a retelling, and nobody could check it against the material.

**Sort alerts into urgent, periodic and silent.** The rule would be easy to test. The same news matters differently depending on the moment and the person, and a fixed class cannot learn that.

**Tie feelings to the kind of product.** A coding tool would have none and a companion all of them. But a preference can make a coding agent better at its work, so the choice belongs to each Core.

**Keep daily life in the field and real life apart.** Nothing could leak. The agent would then act as if a hard day had never happened, and its world would be scenery.

**Give each engine its own database.** Isolation would be complete. Backup and restore would have to agree across three stores.

**Let engines read only the originals.** They would be independent, but each would interpret the same words again and they could disagree.

**Rename first and move the boundaries later, or the reverse.** Each change would be smaller. Every caller would then change twice, and for a while a name would point at the wrong owner.

## Consequences

LINA's records about parts Psyche now owns, such as its 0033 and 0034, need to be retired together with LINA's maintainers.

Two parts of 0005 no longer hold: that affection, friendship, moods and tastes are Atropos's, and that every World event is fiction. In 0006, agents who share a goal were wholly LINA's. Psyche now owns how a room runs, and the product still owns its purpose, who takes part and whether the result is accepted.

### What is built

| Part | Today |
| --- | --- |
| Names | Screens and commands use them. Code identifiers, settings and stored records still hold older ones, which the next change removes |
| Lachesis and Atropos | Split. [`crates/behavior/`](../../crates/behavior/README.md) owns rules, persona, mood, closeness, address and promises, and [`crates/cognition/`](../../crates/cognition/README.md) keeps memory only. `Rules` and `Voice` are separate types, and an approved rule is a record of its own |
| What a Core declares | Built. [Psyche Core](../../apps/psyche-core/README.md#what-a-core-declaration-does) starts the engines, behavior parts, check-ins and spaces that a product declares. What a real room concludes waits in the queue of news, and Lachesis weighs when the agent tells it. `psyche space` prints all of it. A fictional room tells nothing |
| One ledger, three views | Built. Real conversations fill the three schemas, and the file seat keeps the same views in memory. Records from earlier versions stay as they are and are read into the same rows |
| Clotho | The [kernel](../../crates/world/README.md), the four protocols, the life zone and `psyche advise` run. Clotho keeps no persona. How people in the field speak, and how close they are, comes from Lachesis, and a village file of an earlier version only says how someone starts out. A talk in the life zone can change mood, closeness and, rarely, a taste |
| Ranks | Built within one process. Background model calls of every space wait in [one line](../../crates/runtime/src/host/line.rs), a turn of the person stops them, and delayed research takes its turn there. The memory and the judge belong to the conversation and stay outside. Nothing is ranked P2 yet, because nothing tells which change is pressing |
| System One at the door | It drops noise from watched documents. In a [conversation](../../apps/psyche-core/README.md#spaces-beside-the-conversation) it finds what deserves several views or a what-if and opens that room in the background, leaves out evidence that does not help, ends a talk once all agree and weighs whether the conclusion is told. Without a judge nothing opens by itself. Measured with mock judges only |
| Empty studio, `Hypothetical`, links and walls | Built. Clotho brings no space, link or limit. A core [declares them](../../crates/contract/README.md#declare-a-core), with what is always on and the model of each member. A hypothetical room answers with labelled proposals only. What an agent wrote is not learned as an outside source, one original counts once, and a stopped matter is current nowhere |
| Spaces by talking | Built. A person opens, looks up, stops and forgets spaces in their own words with the tool `space`, and `/spaces` shows them. The coding agent follows its folder from the start, quietly, and catches up once on return. No file has to be written. A village file can be imported |
| Domain zone | Built for documents. A declared real space with the protocol `observe` [follows the folder of the conversation](../../apps/psyche-core/README.md#a-space-that-watches-your-documents), gathers what changed on a board and promotes exact words to Atropos with the document as their source. A cheap background model reads, and a delayed batch takes longer questions. Web pages and other sources are not connected |
| Domain alerts | Built. News from a watched space waits in one queue, and Lachesis weighs when to tell it, with the rhythm and the feedback that the person gives in words |

`0.0.1` includes a first connection of the domain zone, from watching to gathering, and one Lachesis persona and mood throughout the field. The [design map](../../.design-map/map.json) holds the mechanisms, tests and research, and its cards for this record are open to implementation.

A later change must not let mood reach work, must not give Clotho a voice of its own, must not decide a Core's behavior parts from the kind of product, must not name Clotho's digest as the source of a memory, must not let one space's switch or settings govern another, must not put a default space, background policy or limit into Clotho, must not let a supposition become a fact, must not pass messages between spaces through Atropos, and must not make a projection the only copy of anything.
