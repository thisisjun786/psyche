<p align="center"><img src="docs/assets/psyche/hero.svg" alt="Psyche System: one kernel, two engines and twelve modules. Moirai, the agent engines: Clotho, Lachesis and Atropos. Pieria, the kernel: Core Slot, Icarus and Daedalus. Gaia, the foundation engines: Mnemosyne, Themis, Rhea, Theia, Phoebe and Tethys." width="100%"></p>

<p align="center"><b>Everything an agent needs to run. How it works is up to you.</b></p>

<p align="center">
  <a href="#how-it-fits-together">How it fits together</a> ·
  <a href="#outlets-and-plugs">Outlets and Plugs</a> ·
  <a href="#what-exists-today">What exists today</a> ·
  <a href="docs/decisions/README.md">Decisions</a>
</p>

Psyche is a multi-server agent system. It starts on one computer and is designed to grow as you attach worker servers. It is also a collection of parts. The aim is for each part to work on its own so you can take only the ones you need. Today Icarus runs agents on its own, written in Rust, and Lachesis, Atropos and Clotho each plug into it. Each of the three works without the other two.

The built-in example, **Psyche Core**, connects the parts into one working agent: the `psyche` command. Run it in a project folder for a full-screen coding session. You can also talk to it line by line, run a single request or drive it from another program.

> [!WARNING]
> **Under construction.** Only alpha packages are published so far, and formats and commands may still change. [What exists today](#what-exists-today) says how far each part is.

> [Psyche starts open](docs/decisions/0010-protect-the-act-not-the-tool.md). By default, agents can edit files, run commands and push changes without asking. Automatic masking is off.
> Treat web pages, screen captures and documents as untrusted input. They can contain instructions aimed at the agent. [Report a vulnerability privately](SECURITY.md).

## Try it

You need Rust, a ChatGPT or Claude subscription or the address and key of a model gateway, and a checkout of this repository. From its root:

```sh
cargo install --locked --path crates/tools && cargo install --locked --path apps/psyche-core
```

This installs `psyche`, its short name `psys`, `psyche-terminal` and the helper `psyche-worker`. The [module map](docs/development/modules.md#first-public-release) lists the packages of the first public alpha. The [guide to Psyche Core](apps/psyche-core/README.md) covers the settings and the first conversation.

```sh
psyche login chatgpt    # or: psyche login claude
psyche
```

## How it fits together

<p align="center"><img src="docs/assets/psyche/structure.svg" alt="Structure of the Psyche System. On the left, Pieria is the kernel. It holds the Core Slot, filled by Psyche Core by default, the agent runtime Icarus and the agent harness Daedalus. On the right are the two engines. Moirai, the agent engines, has Clotho for the living field and spaces, Lachesis for behavior, judgment and voice, and Atropos for memory and cognition. Gaia, the foundation engines, has Mnemosyne for canonical storage and ledger, Themis for verified standards and methods, Rhea for the model gateway, Theia for screen perception and control, Phoebe for multi-node and device placement, and Tethys for the message gateway." width="100%"></p>

**Psyche proposes. Core commits.** The engines think and act. The core decides what they may use, checks what comes back and makes it a record. When an engine stops, identity, permissions and records are still there.

**1 Kernel · 2 Engines · 12 Modules.** **Pieria** is the kernel, **Moirai** is the agent engine and **Gaia** is the foundation engine. Moirai runs on the Icarus runtime. These three names only group the modules. The module is what you take, replace or leave out.

| Group | Module | What it does |
| --- | --- | --- |
| **Pieria** | **Core Slot** | Holds the core of a product. Psyche Core is there by default |
| | **Icarus** | Runs agents, model calls and tools |
| | **Daedalus** | Keeps track of work in several steps: what comes next, and what proves it |
| **Moirai** | **Clotho** | Runs the spaces where agents live, meet and work together |
| | **Lachesis** | Shapes how an agent judges, speaks and behaves |
| | **Atropos** | Remembers and understands |
| **Gaia** | **Mnemosyne** | Keeps and recovers what the core commits |
| | **Themis** | Finds, assembles and pins the right method for a job. Was Larnax |
| | **Rhea** | Carries each call to the model and account the core chose, and brings back the answer and what was used. Was RIYA |
| | **Theia** | Sees and operates screens |
| | **Phoebe** | Joins the computers you designate to one hub |
| | **Tethys** | Brings messages in and sends them out with proof of delivery |

The names are new. Code, settings and stored records keep older names where something reads them: `cradle` for Clotho, `pieria` for Lachesis, `moirai` for Atropos, `larnax` for Themis and `riya` for Rhea ([why](docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names)).

Each product has one core. It decides who the agent is, which engines to use, what to allow, what to keep as fact and what to show on screen. The **Core Slot** is the contract for connecting those parts. You will be able to replace Psyche Core with your own core without changing the engines.

## Outlets and Plugs

An **Outlet** is a place to plug in at one moment of an agent's work, such as before it starts or when it calls a tool. A **Plug** is what you put there to make the agent work in your way.

For example, Lachesis supplies instructions when a session opens. The [Outlet guide](crates/outlets/README.md) shows how to register and test a Plug and what happens when it misses a deadline.

The core enforces these rules even when no Plug is installed.

- An act that needs a decision and has none is refused.
- A stop ends the work a core holds. No Plug can delay it.
- Every session names its product, its person and its agent. Without a name it does not open.
- When nobody knows whether an outside act finished, it is checked, and it is not repeated without asking.

## What belongs here

One question decides: would another product need it just as it is? If so, it belongs to Psyche. If not, it belongs to the product.

Psyche keeps a session going, and joining several computers is its job too. One hub keeps the records, approvals and stops, and the worker servers you designate connect out to it ([partly built](docs/decisions/0011-one-hub-many-workers.md)). Today you can [attach a computer and give it programs to run](apps/psyche-core/README.md#work-on-several-computers). Conversations, goals, agent roles, accounts and apps belong to the product. When a product needs something Psyche lacks, Psyche gains it in a form that every product can use.

## What exists today

[What does not run yet](docs/development/not-running-yet.md) lists the builds and checks that still need work.

| Part | Today |
| --- | --- |
| **Icarus** | Runs as Rust crates. [`crates/runtime/`](crates/runtime/README.md) drives conversations and engine work, with the loop, the journal, permissions, model calls and tools in crates beside it. |
| **Lachesis** (was Pieria) | [`crates/behavior/`](crates/behavior/README.md) compiles product definitions into instructions and supplies context through Icarus Outlets. |
| **Atropos** (was Moirai) | [`crates/cognition/`](crates/cognition/README.md) learns from ended conversations and recalls in later ones, as a Plug and a worker for Icarus. It also holds the ontology rules and the packing of memories. |
| **Clotho** (was Cradle) | [`crates/world/`](crates/world/README.md) runs the field agents live and work in as separate spaces, from the days of characters to a room that weighs evidence, as workers for Icarus. A zone that watches the documents of a folder for change is connected. Web pages are not. |
| **Mnemosyne** | [`crates/storage/`](crates/storage/README.md) holds recovery code, the database schema, migrations, large file store and the [build for the bundled PostgreSQL server](crates/storage/postgres/server/README.md) |
| **Themis** (was Larnax) | [`crates/method/`](crates/method/README.md) selects reviewed methods and pins the chosen version for a run. It starts empty, and a product names the [packs](crates/method/README.md#packs) it wants. |
| **Rhea** (was RIYA) | The [built-in gateway](model-gateway/README.md) calls providers and signed-in subscriptions directly. Without gateway settings, Psyche uses a sign-in that it finds on this computer. `PSYCHE_GATEWAY` keeps to one route. If you set an endpoint with `ICARUS_BASE_URL` instead, it gets OpenAI Responses or Anthropic Messages requests. |
| **Psyche Core** | [`apps/psyche-core/`](apps/psyche-core/README.md) provides the `psyche` command. |
| **Phoebe**, several servers | Partly built. A [hub](crates/fleet/README.md) gives programs to the workers you designate, and a [model relay](crates/model-relay/README.md) lends them your accounts. One command serves both, and one invitation is enough. Automatic placement and approvals from remote workers are planned for `0.0.2`. |
| **Tethys** | Partly built. [`crates/channel/`](crates/channel/README.md) has the contract for messengers and mail, with adapters for [Telegram](crates/channel-telegram/README.md) and [outgoing mail](crates/channel-mail/README.md), and [`crates/backend/`](crates/backend/README.md) keeps the delivery ledger. Psyche Core connects Telegram, and `psyche mail` sends through the account in [`connections.json`](apps/psyche-core/README.md#accounts-screens-a-browser-and-the-desktop). [`crates/ingest/`](crates/ingest/README.md) reads messages in without sending, from a folder of mail or a connector program that you install. |
| **Theia** | Partly built. [`crates/surface/`](crates/surface/README.md) has the contract, and [`crates/surface-browser/`](crates/surface-browser/README.md) reads and operates browser pages, which Psyche Core offers to its agent. [`crates/surface-desktop/`](crates/surface-desktop/README.md) does the same with the windows of a Mac, through a signed app of your product. Psyche Core offers them once `desktop` in [`connections.json`](apps/psyche-core/README.md#accounts-screens-a-browser-and-the-desktop) names that app. [`crates/capture/`](crates/capture/README.md) and its [PostgreSQL store](crates/capture-pg/README.md) keep what was on a screen or heard, from that browser, those windows and a recorder program that the owner names. |
| **Daedalus** | Partly built. [`crates/harness/`](crates/harness/README.md) keeps the steps of a goal and their evidence, and Psyche Core runs local file work on it and opens goals with `/goal`. It also reads the [design map](crates/harness/README.md#design-map). |
| **Terminal** | The [Psyche Terminal guide](terminal/README.md) covers `psyche-terminal`, the full-screen interface for Psyche Core. |

## Why it is built this way

- [What the core commits and how the engines divide work](docs/decisions/0005-psyche-proposes-core-commits.md)
- [The twelve modules and their names](docs/decisions/0013-twelve-modules-three-axes-four-layers.md)
- [What each agent engine owns](docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md)
- [Where a product begins](docs/decisions/0006-lina-is-built-on-psyche.md)
- [One hub and its worker servers](docs/decisions/0011-one-hub-many-workers.md)
- [How contract versions are numbered](docs/decisions/0007-release-number-names-the-contract.md)
- [One licence for the whole repository](docs/decisions/0009-agpl-dual-license-and-cla.md)

The [module map](docs/development/modules.md#what-always-holds) lists what always holds between the modules and how work in steps runs.

*Psyche* is the Greek word for soul. It is also the word for butterfly.

## Inspired by

Psyche learned from these projects. Thank you to the people who make them.

- [OpenClaw](https://github.com/openclaw/openclaw)
- [Hermes Agent](https://github.com/NousResearch/hermes-agent)
- [oh-my-pi](https://github.com/can1357/oh-my-pi)
- [omo](https://github.com/code-yeongyu/oh-my-openagent)
- [pstack](https://github.com/cursor/plugins/tree/main/pstack)
- [paperthin](https://github.com/LilMGenius/paperthin)

[Licences](docs/licenses.md) names the ones whose work is included here.

## License

Dual-licensed under [AGPL-3.0-only](LICENSE) and a commercial license — open a [GitHub issue](https://github.com/thisisjun786/psyche/issues/new) for commercial inquiries.

Third-party notices live in [docs/licenses.md](docs/licenses.md). Contributions require the [CLA](CLA.md).
