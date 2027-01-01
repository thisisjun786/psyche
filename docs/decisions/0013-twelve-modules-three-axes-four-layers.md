# 0013. One host, two engines and twelve modules, and each module is replaced by itself

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · Amends [0005](0005-psyche-proposes-core-commits.md), [0006](0006-lina-is-built-on-psyche.md), [0007](0007-release-number-names-the-contract.md), [0011](0011-one-hub-many-workers.md) and [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md)

This is Brand v1.2. Who owns what is settled here. The [design map](../../.design-map/map.json) holds the mechanisms, their tests and what is built.

## The names

**1 Host · 2 Engines · 12 Modules.**

| Group | Module | What it owns |
| --- | --- | --- |
| **`PIERIA · HOST`** | **Core Slot** | The place a product's core fills, and the floor every core stands on |
| | **Icarus** (L0) | Runs one session: the loop, model calls, tools and child sessions |
| | **Daedalus** (L1) | Runs work of several steps: its ledger, dependencies, step states and evidence slots |
| **`MOIRAI · AGENT ENGINE`** | **Clotho** | The living field: what happens around an agent |
| | **Lachesis** | How an agent judges, speaks and acts |
| | **Atropos** | What an agent knows, and the `directory` of people, teams and organizations |
| **`GAIA · FOUNDATION ENGINE`** | **Mnemosyne** | Stores originals and the ledger, restores them together and carries out withdrawal |
| | **Themis** (L2) | Methods: skills, work kits and scenarios. Was Larnax |
| | **Rhea** | Runs remote and local models. Was RIYA |
| | **Theia** | Sees and operates screens, and is the way in for the senses of a device |
| | **Phoebe** | Joins computers: the hub, outbound workers, leases and placement |
| | **Tethys** | Carries messages in and out |

Engines (`Moirai`, `Gaia`) and `Pieria` are architectural grouping names. The actual unit of replacement, record ownership, and acyclic isolation is the individual module (1+ Cargo crates). Legacy code/map identifiers named `engine` refer to this module unit. Intra-host dependency flows one-way: `permission → Icarus → kit`. Each part in that line may be used by those to its right and never uses them.

Work is built in four layers, and each rests on the one before it.

| Layer | Held by | Its question |
| --- | --- | --- |
| L0 | Icarus | How does one session run? |
| L1 | Daedalus | Which step is next, and what would prove it? |
| L2 | Themis | By which method? |
| L3 | The product's core | What is it for, and is it accepted? |

**Old names stay where something already reads them.** Stored identifiers, applied migrations, the address `/riya/v1/`, settings such as `PSYCHE_GATEWAY=RIYA` and `RIYA_ACCOUNT`, the card IDs of the design map and its JSON key `engines` do not change. There `larnax` means Themis and `riya` means Rhea, as `cradle`, `pieria` and `moirai` mean the engines of [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names).

### Package names

| Kind | Pattern | Names |
| --- | --- | --- |
| A part that stands alone | `psys-<role>` | `psys-harness`, `psys-forge`, `psys-channel`, `psys-ingest`, `psys-surface`, `psys-capture` |
| One platform or service of a family | `psys-<family>-<target>` | `psys-surface-browser`, `psys-surface-desktop`, `psys-channel-telegram`, `psys-channel-mail`, `psys-ingest-discord`, `psys-ingest-imessage`, `psys-ingest-mail`, `psys-ingest-slack`, `psys-ingest-calendar` |
| A PostgreSQL adapter | `psys-<target>-pg` | `psys-seat-pg`, `psys-recall-pg`, `psys-fleet-pg`, `psys-ingest-pg`, `psys-capture-pg` |
| An official pack | `psys-pack-<domain>` | `psys-pack-coding`, `psys-pack-general` |

`psys-surface-mobile`, `psys-surface-glasses` and `psys-record-pg` follow when there is code for them. A package is created with its first working feature and never to hold a name.

`psyche-system` exposes the modules side by side under their names: `psyche_system::lachesis`, `::daedalus`, `::theia`, `::tethys` and so on. `pieria`, `moirai` and `gaia` group modules in documents only. The aliases that `0.0.1-alpha.1` published stay until `0.1.0` and are then removed.

## The choice

A person asks an agent to watch a shared mailbox, pull the figures out of a supplier's web page and send a summary every Friday. That takes a mailbox, a screen, several steps, a method and a delivery. Each could be built into the core, into the session runner or into a product. Who owns which?

Each of the five is a module of its own, because another product needs each one unchanged ([0006](0006-lina-is-built-on-psyche.md)). A product can take one, leave another out or replace a third without touching the rest.

### The floor of the Core Slot

These belong to the slot, so no product has to write them and none can lose them:

- committing records ([0005](0005-psyche-proposes-core-commits.md)) and checking approvals ([0002](0002-approve-the-exact-act.md))
- issuing an `EvidenceRef` for a checked result ([0003](0003-core-proves-completion.md))
- the clock and schedules
- the runners for receipts, traces, diagnosis and evaluation
- the shared adapter for Git sync and merging, `psys-forge`

### Who closes a goal

The core holds what a goal means, its priority, who answers for it and the final acceptance. Daedalus, in `psys-harness`, holds the ledger of the work, the dependencies, **the only state machine for steps** and the slots for evidence. It reports at most that a goal **can be accepted**. It never closes one.

A step whose outcome nobody knows stays `outcome_unknown` and is checked before it runs again ([0004](0004-check-before-retry.md)). A failure goes back to the step that caused it with its evidence. It never counts as progress.

### Gaia decides nothing with a model

No Gaia module asks a model what to do. Rhea runs models, remote ones and local ones for embedding, reranking, vision and speech, and hands the result back as material. What it means is for an agent engine or the core to judge.

### In, kept, used

What reaches Psyche from outside passes three stages. Each stage has one owner.

**1. The way in moves data and judges nothing.** It owns no store of originals.

- **Tethys has two separate halves.** `channel` is the direct conversation: messages to the agent, approval cards, notices and mail it sends. A body is deleted once it is handled, a duplicate is ignored, and a ledger of five states that a restore never winds back proves each delivery. `ingest` only reads messages that were meant for the person. Originals are kept, edits and deletions are followed, rooms can be left out, and it states what it has covered and what it has not.
- **Theia sees and operates screens by fixed rules, without a model.** It is open by default ([0010](0010-protect-the-act-not-the-tool.md)). One agent holds the keyboard and pointer on a short lease, and gives way at once when the person types or clicks.
  - The browser host may be written in TypeScript, the one exception to Rust. The browser behind it is a plug: Chromium through Playwright, or a light one that speaks the DevTools protocol, such as Blood Browser.
  - A browser agent from elsewhere is an external worker of Icarus with a kit or skill from Themis.
  - On macOS Psyche ships a Swift library only. The signed app, the consent screen and the vault stay with the product.
- **The senses of a device** enter through Theia too.

**2. Mnemosyne keeps three stores of originals, equal in rank,** beside the one ledger `psyche_seat`.

| Store | What it holds | What sets it apart |
| --- | --- | --- |
| `record` | The original of each session | Its address has a prefix of its own. The existing `record:` stays for what the ledger derives |
| `ingest` (`psyche_ingest`) | Messages that were read in | Follows edits and deletions at the source |
| `capture` (`psyche_capture`) | What was on the screen and heard by a device | Two tiers: the original, and a permanent table of identifiers. After 30 days the body, the window title and the full address are deleted. The name of the app or site and the time stay |

All three are backed up, restored and withdrawn together with the ledger. Automatic masking stays off, as [0010](0010-protect-the-act-not-the-tool.md) says.

`capture` writes nothing until six things hold:

1. The owner has turned it on, and can see that it runs and stop it at once.
2. Apps, sites and windows that the owner leaves out are never written.
3. Originals and identifiers are separate, so that expiry removes the first and keeps the second.
4. Expiry reaches every copy, index and search entry made from the original.
5. A restored backup applies expiry and withdrawal before anyone can read it.
6. Another person's or product's data cannot be read through it.

**3. Moirai uses what was kept.**

- **Clotho** watches what is going on now. A raw window title is never copied into its permanent records.
- **Atropos** reads all three stores through `OriginalRef` and names them in `made_from`. It does not copy an original that will expire.
- **Lachesis** asks the core for `now()`, which answers from `spans`, and stores no copy.

### One directory for people, teams and organizations

Atropos keeps the `directory`, which says that accounts and senders across `record`, `ingest` and `capture` belong to one person, team or organization. Each entry has a `kind`, such as `person`, `team`, `organization` or `other`, and the directory also holds its outside accounts and who belongs to what.

**It never merges by itself.** It proposes a match, and the owner confirms it before the two are joined. When the owner splits them again, every conclusion that rests on evidence from both sides is cleared up too.

### Plugins from outside run beside Psyche

One runner serves `channel`, `ingest`, `surface` and `capture`. A plugin for another messenger, a recorder or a pair of glasses runs as a program of its own:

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

A restored backup knows less than the world does. Records of `psyche_backend` are therefore sorted into kinds. Approval cards and message bodies are not restored. The ledger of deliveries is never wound back:

`planned → dispatching → uncertain | delivered | failed`

Each entry is keyed by its attempt number and carries a format version. "An attempt was started" is not "it was sent": `AlreadyStarted` must never be read as `Sent::Before`. An uncertain delivery is checked before anything goes out again.

### Where a job runs

Phoebe places a job by the labels it `needs`. `NewJob.node` may name one computer by its ID instead, and then nothing else moves the job there or away ([0011](0011-one-hub-many-workers.md)).

## Alternatives

**Keep seven engines and grow them.** There would be fewer names. Screens, messages and several computers would sit in the core slot, and a product that wants only one would take them all.

**Make each group one replaceable unit.** The picture would be simpler. Replacing storage would then mean replacing the model gateway.

**Let Daedalus close a goal when all evidence is there.** One step fewer. But evidence shows that something exists, not that it is what the person wanted.

**One store for everything that comes in.** One schema and one backup. A screen capture that expires in 30 days, a message its sender deleted and the record of a session follow three different rules.

**One messenger part for talking and reading.** They share sign-ins. But handled messages are deleted in one and kept in the other, and a mistake would send from a mailbox that was only to be read.

**Join accounts automatically when names match.** It would feel clever. A wrong match shows one person's words as another's, or a customer's as a supplier's.

**Install plugins from a registry now.** It would be convenient. It also needs signing, updates and trust, before anyone has used a single plugin.

**Rename every stored identifier.** Code and brand would agree. Applied migrations, backups and links would break, and nobody would gain a feature.

## Consequences

Five older records change in part. Each one says where.

Today the packages are those of the [module map](../development/modules.md). `psys-harness`, `psys-forge`, `psys-surface`, `psys-channel`, `psys-ingest`, `psys-capture` and the packs do not exist yet. Their work is in `psys-method`, `psys-storage` and `psys-backend` or still to be written. Until the code moves, its modules and settings use the old names, and the pictures in the README show v1.1.

A later change must not let a group name become a package, must not let Daedalus or Themis close a goal, must not put a model's judgment into Gaia, must not join two entries of the directory without the owner, must not bring an expired original back, and must not let a restore repeat a delivery.
