# Module map

[Psyche](../../README.md) · [Development](README.md)

**1 Kernel · 2 Engines · 12 Modules.** Pieria is the kernel, Moirai is the agent engine and Gaia is the foundation engine. They only group the modules. The module is what is replaced, owns records and stays free of cycles ([0013](../decisions/0013-twelve-modules-three-axes-four-layers.md)). The [Rust workspace](../../Cargo.toml) contains libraries and tools under `crates/` and the built-in application under `apps/psyche-core/`. The package tables follow the current manifests and show which modules share each package. Modules and the Core Slot never depend on Psyche Core. See [the licence and separation rules](../decisions/0009-agpl-dual-license-and-cla.md).

## First public release

The packages carry their public names and version `0.0.1-alpha.1`. On 2026-12-30, 22 packages were published on [crates.io](https://crates.io/crates/psyche-system) with that version. `psys-fleet`, `psys-fleet-pg`, `psys-backend`, `psys-model-relay`, `psys-surface`, `psys-surface-browser`, `psys-surface-desktop`, `psys-capture`, `psys-capture-pg`, `psys-git-sync`, `psys-channel`, `psys-channel-telegram`, `psys-channel-mail`, `psys-pack-coding`, `psys-pack-general`, `psys-harness`, `psys-ingest`, `psys-ingest-pg`, `psys-connector-runner`, `psys-corpus`, `psys-corpus-pg` and `psys-session-journal-pg` are newer than that upload and come with the next one. For what this page describes, build the [local commands](../../README.md#try-it) from this checkout.

| To get | Package |
| --- | --- |
| The core slot, Icarus and the modules you turn on, in one dependency | `psyche-system` with a [feature](../../crates/psyche-system/README.md#features) for each part |
| The command line with its terminal app | `psys` for `psyche`, `psyche-terminal` and the short name `psys`, and `psys-tools` of the same version for the `psyche-worker` they need |
| A single engine or part | Its own `psys-*` package from the tables below |

The [package rules](../decisions/0013-twelve-modules-three-axes-four-layers.md#package-names) list the names that are still to come. Two packages of that upload have a new name since: `psys-record` is now `psys-session-journal`, and `psys-seat-pg` is now `psys-ledger-pg`. The old uploads are not yanked.

`psys-second-core`, `psys-mock-gateway` and `psys-evaluation` serve tests and evaluations and set `publish = false`.

1. Before each release that adds a name, record the GitHub and crates.io checks for it and the trademark review in each target country. Include Rhea, Themis and potential confusion with Psyche Network and SnoutData Psyche. An available name is not a reservation.
2. Change a package name, its binary targets, the installation instructions and this table together. A Git dependency blocks publication. Avoid the `-sys` suffix, which usually indicates a native library binding.
3. Release the working packages together in the [printed order](versioning.md#making-a-release). Never publish placeholders to reserve names. In a clean environment, install the CLI, add the main and individual library packages to a sample project and exercise a real feature of each.

## Modules

The names are those of [Brand v1.2](../decisions/0013-twelve-modules-three-axes-four-layers.md#the-names). Screens and commands use them, and commands also accept the older ones. The third column is the name that code uses now. Stored records keep the older ones. The folders are current.

| Group | Module | In code today | What runs today |
| --- | --- | --- | --- |
| Pieria, the kernel | **Core Slot** | Core Slot | The contract for a product's core, the assembly kit, permission checks, the clock and the approval relay. |
| Pieria, the kernel | **Icarus** | Icarus | Runs sessions, model calls, tools, compaction and child sessions. |
| Pieria, the kernel | **Daedalus** | Daedalus | Keeps the ledger of a goal, its steps and their evidence in [`crates/harness/`](../../crates/harness/README.md). Psyche Core uses it for the goals and doors of a conversation and for local file work. It also reads and checks [design maps](../../crates/harness/README.md#design-map). |
| Moirai, the agent engine | **Lachesis** | Pieria | Compiles product definitions into instructions and supplies context to Icarus. |
| Moirai, the agent engine | **Atropos** | Moirai | Records and recalls memories, tracks sources and ranks evidence in `crates/cognition/src/mind/` and `crates/cognition/src/moirai/`. |
| Moirai, the agent engine | **Clotho** | Clotho, and Cradle in stored records and files | Runs separate spaces under one kernel in `crates/world/src/space/`, among them daily life and drawing through `crates/world/src/life/` and `crates/world/src/draw/`. |
| Gaia, the foundation engine | **Mnemosyne** | Mnemosyne | Owns every database table and migration, including those of products, with backup, restore, deletion, the bundled PostgreSQL build and large files. |
| Gaia, the foundation engine | **Themis** | Larnax | Selects reviewed methods and pins a version for each run. It is empty until a product names a pack. Hosts supply the tools and verify results. |
| Gaia, the foundation engine | **Rhea** | RIYA | The [built-in gateway](../../model-gateway/README.md) in `psys-model` calls OpenAI-compatible providers and signed-in subscriptions. `psys-model-relay` lends them to worker computers. `psys-embed` runs embedding and reranking models on this computer. The mock server supplies scripted replies for tests. |
| Gaia, the foundation engine | **Theia** | `theia::surface`, `theia::capture` | The contract for seeing and operating a screen, browser pages over the DevTools protocol, and the windows of a Mac. Psyche Core offers the browser pages, and the windows once `desktop` in `connections.json` names a signed app. `psys-capture` holds the originals of what was on a screen or heard. |
| Gaia, the foundation engine | **Phoebe** | `fleet` | A hub, the workers that connect out to it, leases and confirmed stops. |
| Gaia, the foundation engine | **Tethys** | `channel`, `delivery`, `ingest` | The contract for messengers and mail in `psys-channel`, Telegram and outgoing mail as adapters of it, and the delivery ledger of five states in `psys-backend`. Psyche Core uses Telegram, and `psyche mail` sends through the account in `connections.json`. `psys-ingest` reads messages in, from a folder of mail or a connector program, and cannot send. No single service has a built-in reader yet. |

## Layers

| Layer | Packages | May use |
| --- | --- | --- |
| Contracts | `psys-types`, `psys-outlets` | Only a lower contract |
| Modules of Moirai and Gaia | `psys-behavior`, `psys-cognition`, `psys-world`, `psys-model`, `psys-embed`, `psys-storage`, `psys-method`, `psys-capture`, `psys-corpus` | Contracts, never another of these modules or the runtime |
| Packs | `psys-pack-coding`, `psys-pack-general` | `psys-method` only, and never another pack |
| Runtime and adapters | `psys-runtime` with its helper crates, `psys-ledger-pg`, `psys-session-journal-pg`, `psys-recall-pg`, `psys-capture-pg`, `psys-corpus-pg` | Contracts. The runtime uses no engine. An adapter names the one engine it serves and storage. `psys-ledger-pg` also keeps the rows of `psys-backend`, which it knows only by the contract `outlets::rows`. `psys-session-journal-pg` implements the port of `psys-session-journal` |
| Harness | `psys-harness` | Contracts, never the runtime or a module of Moirai or Gaia |
| Several computers | `psys-fleet`, `psys-fleet-pg` | `psys-fleet` uses `psys-contract` to check worker compatibility. Its PostgreSQL ledger uses only it and storage |
| Reading in | `psys-connector-runner`, `psys-ingest`, `psys-ingest-pg` | `psys-ingest` uses the runner, and its adapter uses it and storage |
| Screens | `psys-surface`, `psys-surface-browser`, `psys-surface-desktop` | `psys-outlets`. The browser and the desktop also use `psys-surface` |
| Other Git hosts | `psys-git-sync` | No other Psyche package |
| Messengers and mail | `psys-channel`, `psys-channel-telegram`, `psys-channel-mail` | `psys-outlets`. An adapter also uses `psys-channel`. None names a model, a permission or the ledger |
| Hub | `psys-model-relay` | Contracts and Rhea in `psys-model` |
| Assembly | `psys-kit`, `psys-backend` | Contracts, the runtime and its helper crates. They name no engine. `psys-backend` uses only the contracts, `psys-permission` and, as an option, `psys-channel`. `psys-kit` takes `psys-tools` as an option |
| Applications | `psys`, `psys-evaluation`, `psys-second-core`, `psys-mind-cli` | Everything they assemble |
| Umbrella | `psyche-system` | Contracts, permission, the assembly kit, `psys-backend` and the runtime with its journal. Every other library package is a feature named by its role, off by default. It only re-exports them, and no other package uses it |

[`contracts/module-graph.json`](../../contracts/module-graph.json) lists the exact edges of every package, and [the layer check](ci.md#the-crates) enforces them. Inside the kernel, use goes one way: `permission → Icarus → kit`, so each part may be used only by those to its right. The same check refuses any use between two modules, also in tests. [The umbrella check](ci.md#the-features-of-the-umbrella) builds the system without each module in turn.

## What always holds

- **Kernel, engines, modules.** One kernel, two engines and twelve modules. A group is never a package, and each module can be replaced by itself.
- **Originals and what is made from them stay apart.** Whatever is derived names its original in `made_from`. It can be dropped and built again. The original cannot.
- **Icarus is isolated.** It names no module of Moirai or Gaia. They reach it only through Outlets and Plugs.
- **Mnemosyne keeps three stores of originals of equal rank,** `session`, `ingest` and `capture`, beside the one ledger `psyche_seat`. They are backed up and restored together, and nothing in them expires. With PostgreSQL, Psyche Core keeps every conversation in `psyche_session`, and opens `psyche_ingest` and `psyche_capture` if `connections.json` asks for them. One name, `OriginalRef`, leads from a memory to an entry of any of the three. Without PostgreSQL the session journal is a file, and there are no other two.
- **Mnemosyne has three axes,** all due in `0.0.1`: one PostgreSQL database, an embedded local central Git server, and one store for large files on a local folder or S3. The Git server runs in `crates/storage/`, and Psyche Core uses it for `psyche git`, the agent's `forge` tool and the jobs of a fleet. The running core keeps the originals of conversations, large files of Git and files for the jobs of a fleet in the large-file store ([0013](../decisions/0013-twelve-modules-three-axes-four-layers.md#mnemosyne-stands-on-three-axes)).
- **Long research documents live in Git.** Atropos holds short pieces and the search index, with a link to the exact commit. Nothing syncs back.
- **Tethys delivers safely across a restore.** Talking (`channel`) and reading in (`ingest`) are separate. A delivery is `planned`, `dispatching`, and then `uncertain`, `delivered` or `failed`. The ledger in `crates/outlets/src/delivery.rs` and `psys-backend` has these five states, keyed by the attempt. A restore never winds it back, because it lies in the recovery ledger, outside every backup.
- **Phoebe's workers only connect out.** No worker needs an open port, commits a record or approves an act.
- **Theia sees and operates screens without a model,** and gives way at once when the person uses the keyboard or pointer. Browser pages and the windows of a Mac run today, and Psyche Core keeps what the agent saw in the browser, and what a recorder program saw, in `capture`.
- **Daedalus runs the steps, Themis supplies the methods.** Neither imports the other, and neither closes a goal.
- **Plugins from outside run in one shared connector runner,** as programs of their own with a cleared environment, limits and versioned JSON Lines. The owner installs a program and names its path. `psys-connector-runner` does this, and `psys-ingest` and `psys-capture` use it.

## How work in steps runs

`psys-harness` runs steps this way. Themis does not write required steps and output formats into its methods yet.

1. **Run a step.** A step starts when the steps it depends on have their evidence. One state machine holds the state of every step.
2. **Stop and pick up again.** A stop ends the running step. After a crash, work goes on from the last step with evidence. A step with an outside act and no receipt is `outcome_unknown`, and it is [checked before it is tried again](../decisions/0004-check-before-retry.md).
3. **Prove it by machine.** A step returns `Reports` and ends in an `Outcome`. A step names its evidence before it starts: a test run, a file or a receipt. The worker's own report is not evidence ([0003](../decisions/0003-core-proves-completion.md)).
4. **Send a failure back.** The failed check and its output go to the step that caused it. A lesson worth keeping becomes a proposal for a skill, which is tested before it is used again.
5. **Accept.** When all evidence is there, the goal can be accepted. The core decides.

| Asset | What it is | How it connects |
| --- | --- | --- |
| Skill | How to do one thing. It can grow | A kit or a step names it, and the version is pinned for the run |
| Playbook | The order of steps for one kind of work | It names skills and says which evidence each step owes |
| Work kit | A fixed set of skills, tools and required checks | A step opens one kit. It cannot ask for or grant an approval |
| Scenario | An outcome that a person can start without code | It names a playbook and kits by key. Turning it on approves nothing |

## Core and product contract

The **Core Slot** is the contract a product core implements to connect the engines. An **Outlet** names a point in a run, such as the arrival of a message. A **Plug** supplies behavior at that point. The core checks proposals and commits records. A Plug cannot grant permission or prevent a stop ([0005](../decisions/0005-psyche-proposes-core-commits.md)).

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Psyche Core | AGPL-3.0-only | Built-in Psyche Core, which assembles the engines and provides `psyche`, its short name `psys` and `psyche-terminal` |
| `psys-evaluation` | [`apps/psyche-core/evaluation/`](../../apps/psyche-core/evaluation/README.md) | Psyche Core | AGPL-3.0-only | The `memory-eval` command, which compares memory methods and asks Psyche Core questions at a fixed date. Not published and not part of an installation |
| `psys-kit` | [`crates/kit/`](../../crates/kit/README.md) | Core Slot | AGPL-3.0-only | The assembly kit of a core, not a work kit of Themis: privacy exclusions, background supervision, engine rights, withdrawal, memory actions, tool binding, and the measurements and job slots of a worker computer |
| `psys-fleet` | [`crates/fleet/`](../../crates/fleet/README.md) | Phoebe | AGPL-3.0-only | Hub, roster and workers on other computers: invitations, keys, leases, late results and confirmed stops |
| `psys-fleet-pg` | [`crates/fleet-pg/`](../../crates/fleet-pg/README.md) | Phoebe | AGPL-3.0-only | PostgreSQL ledger of the hub, which commits a transition together with the product's own record |
| `psys-backend` | [`crates/backend/`](../../crates/backend/README.md) | Core Slot, Tethys | AGPL-3.0-only | Parts any core can use in the background: a scheduler clock, an approval relay and, with the feature `channel`, the delivery ledger for the messengers and mail of Tethys |
| `psys-git-sync` | [`crates/git-sync/`](../../crates/git-sync/README.md) | Core Slot | AGPL-3.0-only | Keeps branches in step with another Git host without pushing over the work of others, and merges there on the checks of the exact commit. Works without a database |
| `psys-second-core` | [`crates/second-core/`](../../crates/second-core/README.md) | Core Slot | AGPL-3.0-only | A small product with its own memory and world. CI runs it without Psyche Core on disk, and once without any optional part |
| `psyche-system` | [`crates/psyche-system/`](../../crates/psyche-system/README.md) | Core Slot | AGPL-3.0-only | One dependency for the core slot and Icarus, and a feature for every other module |
| `psys-contract` | [`crates/contract/`](../../crates/contract/README.md) | Core Slot | AGPL-3.0-only | Product declarations including `made_for`, features, agents, world, texts and methods. Also job placement across computers, outbound policies and the parcel that moves a job |
| `psys-outlets` | [`crates/outlets/`](../../crates/outlets/README.md) | Core Slot | AGPL-3.0-only | Outlet and Plug interfaces, private runs, models, session storage and engine commits. Its `requests` feature adds journal replay, request encoding, usage and budget contracts |
| `psys-permission` | [`crates/permission/`](../../crates/permission/README.md) | Core Slot | AGPL-3.0-only | Checks exact outward acts and user decisions against host policy |

Shared schemas and the module graph live in [`contracts/`](../../contracts/README.md). The [Psyche Terminal guide](../../terminal/README.md) covers the `psyche-terminal` command included with Psyche Core.

## Kernel workspace crates

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Icarus | AGPL-3.0-only | Combines the loop, Outlets, journal, permissions and tools. It holds [child sessions](../../crates/runtime/src/children/README.md) and [compaction](../../crates/runtime/src/compact/README.md) |
| `psys-harness` | [`crates/harness/`](../../crates/harness/README.md) | Daedalus | AGPL-3.0-only | The only state machine for the steps of a goal: doors and envelopes, evidence, skipped steps, the slice a worker gets, the goal ledger and the design map |
| `psys-types` | [`crates/types/`](../../crates/types/README.md) | Core Slot | AGPL-3.0-only | Shared identities, calls, journal entries, child recovery and model data |
| `psys-loop` | [`crates/loop/`](../../crates/loop/README.md) | Icarus | AGPL-3.0-only | State transitions for run events and host effects |
| `psys-session-journal` | [`crates/record/`](../../crates/record/README.md) | Icarus | AGPL-3.0-only | The session journal of Icarus: the port of its stores, the file store, deletion, crash recovery and durable approval records. It was `psys-record` in `0.0.1-alpha.1` |
| `psys-model` | [`crates/model/`](../../crates/model/README.md) | Rhea | AGPL-3.0-only | Rhea transport, subscriptions, stream collection, usage counts and judgments |
| `psys-model-relay` | [`crates/model-relay/`](../../crates/model-relay/README.md) | Rhea | AGPL-3.0-only | Answers model calls of worker computers on a private network, with short-lived tokens and receipts |
| `psys-tools` | [`crates/tools/`](../../crates/tools/README.md) | Icarus | AGPL-3.0-only | Tool runner and `psyche-worker` helper |
| `psys-masking` | [`crates/masking/`](../../crates/masking/README.md) | Icarus | AGPL-3.0-only | The default text policy, which passes text through unchanged |

Code that only the runtime uses is a module of `psys-runtime`. Two small packages stay separate for a reason. `psys-loop` builds with `no_std` and takes no external library, which a module could not enforce. `psys-masking` uses no other Psyche package, so any program can take the same default.

## Other modules and adapters

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys-behavior` | [`crates/behavior/`](../../crates/behavior/README.md) | Lachesis | AGPL-3.0-only | Lachesis instruction and context Plugs |
| `psys-cognition` | [`crates/cognition/`](../../crates/cognition/README.md) | Atropos | AGPL-3.0-only | Atropos memory ledger, worker, ontology and recall |
| `psys-mind-cli` | [`crates/mind-cli/`](../../crates/mind-cli/README.md) | Atropos | AGPL-3.0-only | The `psyche-mind` command for working with a local memory ledger |
| `psys-recall-pg` | [`crates/recall-pg/`](../../crates/recall-pg/README.md) | Atropos, Mnemosyne | AGPL-3.0-only | PostgreSQL and pgvector recall store for Atropos |
| `psys-embed` | [`crates/embed/`](../../crates/embed/README.md) | Rhea | AGPL-3.0-only | Runs embedding and reranking models on this computer |
| `psys-world` | [`crates/world/`](../../crates/world/README.md) | Clotho | AGPL-3.0-only | Clotho kernel for spaces, rooms, simulation and drawing worker |
| `psys-storage` | [`crates/storage/`](../../crates/storage/README.md) | Mnemosyne | AGPL-3.0-only | Mnemosyne storage and recovery, large files, moving a job between computers, and the [Git server](../../crates/storage/README.md#the-git-server) of an installation |
| `psys-ledger-pg` | [`crates/seat-pg/`](../../crates/seat-pg/README.md) | Mnemosyne | AGPL-3.0-only | PostgreSQL adapter for the canonical ledger, its receipts and withdrawals. It was `psys-seat-pg` in `0.0.1-alpha.1` |
| `psys-session-journal-pg` | [`crates/session-journal-pg/`](../../crates/session-journal-pg/README.md) | Mnemosyne | AGPL-3.0-only | PostgreSQL store of the conversations, `psyche_session` |
| `psys-capture` | [`crates/capture/`](../../crates/capture/README.md) | Theia | AGPL-3.0-only | Originals of what was on a screen or heard by a device, the time they cover and the contract of their store |
| `psys-capture-pg` | [`crates/capture-pg/`](../../crates/capture-pg/README.md) | Mnemosyne, Theia | AGPL-3.0-only | PostgreSQL store for those originals |
| `psys-corpus` | [`crates/corpus/`](../../crates/corpus/README.md) | Mnemosyne | AGPL-3.0-only | Collects what agents did and how people took it, to teach models later |
| `psys-corpus-pg` | [`crates/corpus-pg/`](../../crates/corpus-pg/README.md) | Mnemosyne | AGPL-3.0-only | PostgreSQL store of that collection, with exports and deletion for the owner |
| `psys-channel` | [`crates/channel/`](../../crates/channel/README.md) | Tethys | AGPL-3.0-only | The contract for the messengers and mail an agent talks through. It needs no permission and no ledger |
| `psys-channel-telegram` | [`crates/channel-telegram/`](../../crates/channel-telegram/README.md) | Tethys | AGPL-3.0-only | Telegram's Bot API, formatting, addressing and gateway state. Sessions, approvals and promises stay in Psyche Core |
| `psys-channel-mail` | [`crates/channel-mail/`](../../crates/channel-mail/README.md) | Tethys | AGPL-3.0-only | Sends mail over SMTP and looks into the Sent folder before anything is sent again |
| `psys-ingest` | [`crates/ingest/`](../../crates/ingest/README.md) | Tethys | AGPL-3.0-only | Reads messages in from connector programs, and the port of their store |
| `psys-ingest-pg` | [`crates/ingest-pg/`](../../crates/ingest-pg/README.md) | Mnemosyne, Tethys | AGPL-3.0-only | The originals of read messages in PostgreSQL, with every version |
| `psys-connector-runner` | [`crates/connector-runner/`](../../crates/connector-runner/README.md) | Tethys, Theia | AGPL-3.0-only | Runs a connector program that the owner installed and named by its path |
| `psys-method` | [`crates/method/`](../../crates/method/README.md) | Themis | AGPL-3.0-only | Themis method selection, package review and kit checks |
| `psys-pack-coding` | [`crates/packs/psys-pack-coding/`](../../crates/packs/psys-pack-coding/README.md) | Themis | AGPL-3.0-only | The coding pack: skills and work kits for software |
| `psys-pack-general` | [`crates/packs/psys-pack-general/`](../../crates/packs/psys-pack-general/README.md) | Themis | AGPL-3.0-only | The general pack: skills, work kits and scenarios for research, screens, media and everyday work |
| `psys-surface` | [`crates/surface/`](../../crates/surface/README.md) | Theia | AGPL-3.0-only | The contract for a screen: looks with their `completeness`, acts, and the lease on keyboard and pointer |
| `psys-surface-browser` | [`crates/surface-browser/`](../../crates/surface-browser/README.md) | Theia | AGPL-3.0-only | Browser pages over the Chrome DevTools Protocol, with sign-ins that last |
| `psys-surface-desktop` | [`crates/surface-desktop/`](../../crates/surface-desktop/README.md) | Theia | AGPL-3.0-only | The windows of a Mac, through a Swift library in the signed app of a product |
| `psys-mock-gateway` | [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | Rhea | AGPL-3.0-only | Local HTTP server for deterministic model tests |

## Older parts that stay

These parts predate the current engines. Each still reads stored data or serves a documented setting. Remove one only after its condition holds.

| Part | Who still uses it | Remove it when |
| --- | --- | --- |
| [Migrations of the original store](../store.md#migrations) in `crates/storage/postgres/migrations/` | Stores created before Psyche Core, `crates/storage/tests/upgrade.sh`, and the restore test for dependency tables. No Psyche program contains them, and `tests/ci/test_original_store.py` keeps it so | No such store is left to upgrade or restore. Then move the files to an archive repository together with that rehearsal and the migration checks |
| Short-fact worker, `Moirai` and `Recall` in `crates/cognition/src/moirai/` | `PSYCHE_MIND=off`, the [evaluation baseline](../../apps/psyche-core/README.md#memory-worker) and cores that use memory without Mind | A release has dropped the setting. Keep `Remember` and the readers of saved facts, because Mind uses them |
| Planned simulation, `World` in `crates/world/src/draw/` and `crates/world/src/schedule.rs` | A `cradle.json` that holds an array, and the assembly kit's tests | A release converts such plans to a village. Keep the answer parser and memory checks in that folder, because `Living` uses them |

## Record ownership

The code follows [0005](../decisions/0005-psyche-proposes-core-commits.md) and the boundary of 0012 between Lachesis and Atropos. A shared event belongs to the world engine (Clotho). Atropos keeps facts, the past and what the person likes. Lachesis keeps rules, mood, closeness and the agent's own tastes. The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.

[0012](../decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) sets where these records go next. The names and boundaries are final. The split between Lachesis and Atropos is built in the engines. The records, the three views and their file seat counterpart exist in `psys-outlets`, `psys-ledger-pg` and `psys-storage`. Psyche Core still writes the records of its earlier engines until they move over. The kernel for spaces, its first room and the `Voices` port run in `psys-world`.

| Module | Records it will own |
| --- | --- |
| **Atropos** | Facts, experience, other people's preferences, the factual history of a relationship, sources, corrections, what was forgotten, and the `directory` of people, teams and organizations with their accounts |
| **Lachesis** | Approved rules, outreach, persona, an agent's own tastes, mood, closeness, forms of address and growth |
| **Clotho** | Spaces, their initial setting and the events in them |
| **Mnemosyne** | One canonical ledger, `psyche_seat`, and a rebuildable schema for each of the three agent engines: `psyche_atropos`, `psyche_lachesis` and `psyche_clotho` |
| **Mnemosyne**, originals | `session` for sessions, `ingest` for messages that were read in and `capture` for screens and devices ([0013](../decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used)) |

A module may read another's conclusions through the core as hints. It writes only its own records.
