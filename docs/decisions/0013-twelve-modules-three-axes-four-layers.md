# 0013. One kernel, two engines and twelve modules, and each module is replaced by itself

**Accepted, partly built** · 2027-01-01, old names ended 2027-01-02 · [Decision index](README.md) · Amends [0005](0005-psyche-proposes-core-commits.md), [0006](0006-lina-is-built-on-psyche.md), [0007](0007-release-number-names-the-contract.md), [0011](0011-one-hub-many-workers.md) and [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md)

This is Brand v1.2. Who owns what is settled here. The [design map](../../.design-map/map.json) holds the mechanisms, their tests and what is built.

## The names

**1 Kernel · 2 Engines · 12 Modules.**

| Group | Module | What it owns |
| --- | --- | --- |
| **`PIERIA · KERNEL`** | **Core Slot** | The place a product's core fills, and the floor every core stands on |
| | **Icarus** (L0) | Runs one session: the loop, model calls, tools and child sessions |
| | **Daedalus** (L1) | Runs work of several steps: its ledger, dependencies, step states and evidence slots |
| **`MOIRAI · AGENT ENGINES`** | **Clotho** | The living field: what happens around an agent |
| | **Lachesis** | How an agent judges, speaks and acts |
| | **Atropos** | What an agent knows, and the `directory` of people, teams and organizations |
| **`GAIA · FOUNDATION ENGINES`** | **Mnemosyne** | Stores originals and the ledger for as long as possible, and restores them together |
| | **Themis** (L2) | Methods: skills, work kits and scenarios |
| | **Rhea** | Runs remote and local models |
| | **Theia** | Sees and operates screens, and is the way in for the senses of a device |
| | **Phoebe** | Joins computers: the hub, outbound workers, leases and placement |
| | **Tethys** | Carries messages in and out |

Engines (`Moirai`, `Gaia`) and `Pieria` are architectural grouping names. The actual unit of replacement, record ownership, and acyclic isolation is the individual module (1+ Cargo crates). Code and map identifiers named `engine` refer to this module unit. **Moirai runs on the Icarus runtime:** its three modules think and remember in sessions that Icarus runs. Inside the kernel, dependency flows one way: `permission → Icarus → kit`. Each part in that line may be used by those to its right and never uses them.

Work is built in four layers, and each rests on the one before it.

| Layer | Held by | Its question |
| --- | --- | --- |
| L0 | Icarus | How does one session run? |
| L1 | Daedalus | Which step is next, and what would prove it? |
| L2 | Themis | By which method? |
| L3 | The product's core | What is it for, and is it accepted? |

**The old module names end before `0.0.1`, with no compatibility code.** Five names go: `cradle` is Clotho, `pieria` is Lachesis, `moirai` is Atropos, `larnax` is Themis and `riya` is Rhea. They leave code, folders, commands, settings, environment variables, addresses, stored keys and the card IDs of the design map.

- **Nothing reads an old name.** There is no alias, fallback, second spelling or warning for one. An old value is an unknown value.
- **What is stored moves once.** A new migration renames it. A migration that has already run keeps its text, because it is the record of what was done.
- **The group names stay.** `Pieria` is the kernel and `Moirai` is the bundle of the three agent engines. Neither ever names a module again.
- **History stays as written.** The file names and the older text of these records, and what an evidence file observed, may use an old name.

Documents and the design map use the new names first. The code follows in one change of its own, and until that is merged it still shows the old ones.

### Package names

| Kind | Pattern | New names |
| --- | --- | --- |
| A part that stands alone | `psys-<role>` | `psys-harness` (Daedalus), `psys-git-sync` (Core Slot), `psys-connector-runner` (shared by Tethys and Theia), `psys-channel` and `psys-ingest` (Tethys), `psys-surface` and `psys-capture` (Theia) |
| One platform or service of a family | `psys-<family>-<target>` | `psys-surface-browser`, `psys-surface-desktop`, `psys-channel-telegram`, `psys-channel-mail` |
| A PostgreSQL adapter | `psys-<target>-pg` | `psys-ingest-pg`, `psys-capture-pg`, `psys-fleet-pg` |
| An official pack | `psys-pack-<domain>` | `psys-pack-coding`, `psys-pack-general` |

**A package is created with its first working feature and never to hold a name.** `psys-surface-mobile` and `psys-surface-glasses` follow when they are needed. The readers for Discord, iMessage, mail, Slack and calendars start as modules inside `psys-ingest`. One becomes a package when it brings a heavy dependency or needs one operating system.

**Two of the 27 packages have a new name, and 25 keep theirs.**

| Before | Final name | Why |
| --- | --- | --- |
| `psys-record` | `psys-session-journal` | It is the session journal of Icarus. It is not a store of originals |
| `psys-seat-pg` | `psys-ledger-pg` | It is the adapter for the one ledger, its receipts and deletions |

What `0.0.1-alpha.1` published under the old ones is not yanked.

`psyche-system` offers every module in one dependency. Without a feature it is the Core Slot and Icarus, and each other part is turned on by name.

- **Its features are named by role,** which is the package name without `psys-`: `channel`, `ingest`, `capture`, `surface-browser`, `git-sync`, `pack-coding`. A PostgreSQL adapter is a feature like any other, and `pg` turns on all of them. A new brand name never breaks a product's manifest.
- **Its paths are named by module:** `psyche_system::daedalus`, `::lachesis`, `::atropos`, `::clotho`, `::mnemosyne`, `::themis`, `::rhea` and `::phoebe`. A module with two halves has both below it: `::tethys::channel` and `::tethys::ingest`, `::theia::surface` and `::theia::capture`. `connector_runner` and `session_journal` stand at the top.
- The aliases that `0.0.1-alpha.1` published are removed before `0.0.1`. `pieria` and `moirai` are never used again for something else. Like `gaia`, they group modules in documents only.

### Words that are easy to confuse

| Word | Means | Is not |
| --- | --- | --- |
| `session`, `ingest`, `capture` | The three stores of originals | `record`, which means a row of `psyche_seat.records` and its address `record:`, derived from the ledger |
| `Reports`, `Outcome` | What a step of Daedalus tells and how it ended | A report document that a product shows, a delivery receipt, or `contract::handoff::Outcome`, which ends work handed to another app |
| `completeness` | How much of a screen one look of Theia could read | `capture.coverage`, the stretches of time that were captured |
| `surface` | What Theia operates | The `surface` in `approval.rs`, where a person answers an approval |
| `notices` | The news that Lachesis weighs | The notice in the delivery ledger that a delivery has ended |
| `kit`, `slot`, `pack` | `psys-kit` assembles a core. The Core Slot is where that core goes. A pack brings methods | A work kit of Themis, which is one fixed method. A job slot, which is room for a job on a worker |
| `forge`, `backend`, `seat` | The Git server whose database is `psyche_forge`. The clock, approval relay and shared state. The ledger `psyche_seat` | `psys-git-sync`, which talks to any Git host |
| `kernel`, `host` | The kernel is Pieria. A host is the program of a product that fills the Core Slot, or a computer that Phoebe joins | The kernel of Clotho, which runs its spaces |
| `directory` | The people, teams and organizations that Atropos knows | The list of workers that the hub keeps, or the contacts policy of Lachesis |

## The choice

A person asks an agent to watch a shared mailbox, pull the figures out of a supplier's web page and send a summary every Friday. That takes a mailbox, a screen, several steps, a method and a delivery. Each could be built into the core, into the session runner or into a product. Who owns which?

Each of the five is a module of its own, because another product needs each one unchanged ([0006](0006-lina-is-built-on-psyche.md)). A product can take one, leave another out or replace a third without touching the rest.

### The floor of the Core Slot

These belong to the slot, so no product has to write them and none can lose them:

- committing records ([0005](0005-psyche-proposes-core-commits.md)) and checking approvals ([0002](0002-approve-the-exact-act.md))
- issuing an `EvidenceRef` for a checked result ([0003](0003-core-proves-completion.md))
- the clock and schedules
- the runners for receipts, traces, diagnosis and evaluation
- the shared adapter for Git sync and merging, `psys-git-sync`

### Who closes a goal

The core holds what a goal means, its priority, who answers for it and the final acceptance. Daedalus, in `psys-harness`, holds the ledger of the work, the dependencies, **the only state machine for steps** and the slots for evidence. Its steps return `Reports` and end in an `Outcome`. It says at most that a goal **can be accepted**. It never closes one.

A step whose outcome nobody knows stays `outcome_unknown` and is checked before it runs again ([0004](0004-check-before-retry.md)). A failure goes back to the step that caused it with its evidence. It never counts as progress.

### Gaia decides nothing with a model

No Gaia module asks a model what to do. Rhea runs models, remote ones and local ones for embedding, reranking, vision and speech, and hands the result back as material. What it means is for an agent engine or the core to judge.

### In, kept, used

What reaches Psyche from outside passes three stages. Each stage has one owner.

**1. The way in moves data and judges nothing.** It owns no store of originals.

- **Tethys has two separate halves.** `channel` is the direct conversation: messages to the agent, approval cards, notices and mail it sends. Bodies are kept, a duplicate is ignored, and a ledger of five states that a restore never winds back proves each delivery. `ingest` only reads messages that were meant for the person. Originals are kept, an edit or a deletion at the source is added as a new version, rooms can be left out, and it states what it has covered and what it has not.
- **Theia sees and operates screens by fixed rules, without a model.** It is open by default ([0010](0010-protect-the-act-not-the-tool.md)). One agent holds the keyboard and pointer on a short lease, and gives way at once when the person types or clicks. Each look states its `completeness`, so that a page read in part never passes for a whole one.
  - The browser host may be written in TypeScript, the one exception to Rust. The browser behind it is a plug: Chromium through Playwright, or a light one that speaks the DevTools protocol, such as Blood Browser.
  - A browser agent from elsewhere is an external worker of Icarus with a kit or skill from Themis.
  - On macOS Psyche ships a Swift library only, which includes `Outbox.swift`. The signed app, the consent screen and the vault stay with the product.
- **The senses of a device** enter through Theia too.

**2. Mnemosyne keeps three stores of originals, equal in rank,** beside the one ledger `psyche_seat`.

| Store | What it holds | What sets it apart |
| --- | --- | --- |
| `session` (`psyche_session`) | The original of each session | Its address has a prefix of its own. The existing `record:` stays for what the ledger derives |
| `ingest` (`psyche_ingest`) | Messages that were read in | Notes edits and deletions at the source, and keeps the earlier versions |
| `capture` (`psyche_capture`) | What was on the screen and heard by a device | The original, with the window title and the full address, and an index by app, site and time |

Each is a package of its own, and none sits above another. The ledger of Mnemosyne ties their sources together, so all three are backed up and restored with it. Automatic masking stays off, as [0010](0010-protect-the-act-not-the-tool.md) says.

**All three keep everything, with no expiry date** ([0001](0001-forget-originals-keep-later-understanding.md)). PostgreSQL compresses large values by itself (TOAST), and large attachments are stored apart. Only when a disk is really filling up are old originals moved to a compressed archive and temporary logs cleared. No record is marked as forgotten or sorted by how long it may live.

**What is collected for learning stays apart from the operating ledger.**

- `psyche_corpus` (packages `psys-corpus` and `psys-corpus-pg`) is a normalized schema of seven tables that points to originals by address and copies none. `outlets::Corpus` fills it through `observe` and `signal` without making anyone wait. It records `origin`, `generation`, `replay_of`, `root` and `job`, with the `route` and `model`. Filtering happens on export, and a running agent never reads it.
- A product may declare a `feedback` block in its contract, with `signals` and a slot for `explicit` ratings.

**PostgreSQL is the one default store** for all of these: `session` (with `psys-session-journal-pg`), `ingest`, `capture`, `psyche_seat` and `psyche_corpus`. Storage stays behind a port that can be exchanged, so that a light mode without a database server, on local files or SQLite, can be attached later.

`capture` is a feature that the owner turns on and can stop at any time. Apps, sites and windows can be left out in the settings, and by default none is. What belongs to one person is not read by another, as everywhere.

**3. Moirai uses what was kept.**

- **Clotho** watches what is going on now.
- **Atropos** reads all three stores through `OriginalRef` and names them in `made_from`, so an answer can lead back to the original.
- **Lachesis** asks the core for `now()`, which answers from `spans`, and stores no copy.

### Mnemosyne stands on three axes

All three belong to `0.0.1`, and each counts as built only when the core, the command line, agents and workers really use it.

1. **One PostgreSQL database.** It holds the three stores of originals, the ledger `psyche_seat`, the views of the three agent engines, supporting tables and the seven tables of `psyche_corpus`. The model deletes with plain tools.
2. **An embedded local central Git server,** written in Rust. Its code moves here from LINA. It speaks smart HTTP and keeps issues, pull requests, machine checks and merges fast and local. Syncing with GitHub, checks by GitHub Actions and the address of another forge are optional.
3. **One store for large files.** A local folder and S3 keep the same contract. Git commits only the standard pointer of three lines. Transfers stream, with signed addresses for S3, and attachments of conversations, mail, captures and desks all go there.

**Long research documents live in Git, and Atropos holds what was learned from them.** A document or report is written and versioned in a repository of the Git server. Atropos gets short pieces, such as an argument, a fact, a decision or a relation, and the search index, each with a link to the exact commit (`made_from`, `Version`). This goes one way. Nothing syncs text back and forth between the database and Git.

**What exists only once is kept in the canonical layer.** The `directory` and anything a person edited directly are originals. They never live only in a view that a restore drops and builds again.

**How often to back up is a separate decision.** Automatic backups, their schedule and how long they are kept are not settled here. The schemas, the registration of every table and the delivery ledger that a restore never winds back fit together from the start.

### One directory for people, teams and organizations

Atropos keeps the `directory`, which says that accounts and senders across `session`, `ingest` and `capture` belong to one person, team or organization. Each entry has a `kind`, such as `person`, `team`, `organization` or `other`, and the directory also holds its outside accounts and who belongs to what.

**It never merges by itself.** It proposes a match, and the owner confirms it before the two are joined. When the owner splits them again, every conclusion that rests on evidence from both sides is cleared up too.

### Plugins from outside run beside Psyche

One **connector runner**, `psys-connector-runner`, serves `channel`, `ingest`, `surface` and `capture`. A plugin for another messenger, a recorder or a pair of glasses runs as a program of its own:

- in a separate process group, after `env_clear()`, with only the variables that `pass_env` lists
- with versioned JSON Lines on standard input and output, and its `stderr` discarded
- within limits on time and size, and with a fixed set of error codes

**For now this covers a local program that the owner installed and named by its path.** Psyche downloads nothing, installs nothing and manages no versions of plugins. That waits until real use shows what it needs.

### Themis is empty until someone fills it

Themis holds **skills**, which can grow, **work kits**, which are fixed, and **scenarios**, which need no code and are made in the Scenario Studio. Without a pack it holds none of them.

- A work kit has no `ask_first`. What needs an approval is the core's to say.
- **Turning a scenario on approves nothing** ([0002](0002-approve-the-exact-act.md)). The exception is what the person agreed to beforehand: a regular delivery with its recipient and content, and the report of a promise.
- Themis runs no step and closes no goal. Themis and Daedalus never import each other. The core connects them.
- A new method is adopted when it wins a paired comparison on an inexpensive model, with the same cases, model and effort on both sides. The card `pillar/eval-and-trace` holds the rule.

### A restore never sends twice

A restored backup knows less than the world does. Everything in `psyche_backend` is backed up and restored, including approval cards and message bodies. Only one thing is never wound back, the ledger of deliveries:

`planned → dispatching → uncertain | delivered | failed`

Each entry is keyed by its attempt number and carries a format version. "An attempt was started" is not "it was sent": `AlreadyStarted` must never be read as `Sent::Before`. An uncertain delivery is checked before anything goes out again. An approval card that comes back open cannot send twice either, because the ledger is asked first.

### Where a job runs

Phoebe places a job by the labels it `needs`. `NewJob.node` may name one computer by its ID instead, and then nothing else moves the job there or away ([0011](0011-one-hub-many-workers.md)).

## Alternatives

**Keep seven engines and grow them.** There would be fewer names. Screens, messages and several computers would sit in the core slot, and a product that wants only one would take them all.

**Make each group one replaceable unit.** The picture would be simpler. Replacing storage would then mean replacing the model gateway.

**Let Daedalus close a goal when all evidence is there.** One step fewer. But evidence shows that something exists, not that it is what the person wanted.

**One store for everything that comes in.** One schema and one backup. A screen capture, a message that its sender edits later and the record of a session differ in size, in pace and in how they change.

**One messenger part for talking and reading.** They share sign-ins. But a mistake would then send from a mailbox that was only to be read.

**Join accounts automatically when names match.** It would feel clever. A wrong match shows one person's words as another's, or a customer's as a supplier's.

**Install plugins from a registry now.** It would be convenient. It also needs signing, updates and trust, before anyone has used a single plugin.

**Keep the old names where something reads them, and aliases until `0.1.0`.** This was the earlier choice. Nothing would break for the few who run an alpha. Every reader of the code, and every agent that edits it, would have to know two names for five modules, and `pieria` and `moirai` would mean both a module and a group.

## Consequences

Five older records change in part. Each one says where.

Today the packages are those of the [module map](../development/modules.md). The two renames are done. Of the new packages above, `psys-harness`, `psys-surface`, `psys-surface-browser`, `psys-surface-desktop`, `psys-capture`, `psys-capture-pg`, `psys-git-sync`, `psys-fleet-pg`, `psys-session-journal-pg`, `psys-corpus`, `psys-corpus-pg`, `psys-channel`, `psys-channel-telegram`, `psys-channel-mail`, `psys-ingest`, `psys-ingest-pg`, `psys-connector-runner`, `psys-pack-coding` and `psys-pack-general` exist, and Themis holds no method without a pack. Until the code moves, its modules and settings use the old names. That move is the next change, and `0.0.1` does not ship before it. A backup or a settings file of an alpha is not read under an old name afterwards. The pictures in the README show v1.2.

A later change must not bring back an old module name or an alias for one, must not let a group name become a package, must not let Daedalus or Themis close a goal, must not put a model's judgment into Gaia, must not join two entries of the directory without the owner, must not give originals an expiry date, must not sync research documents both ways, and must not let a restore repeat a delivery.
