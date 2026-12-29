<p align="center"><img src="docs/assets/psyche/psyche-system.svg" alt="Psyche System and its seven engines: Icarus, Pieria, Moirai, Cradle, Mnemosyne, Larnax and RIYA" width="100%"></p>

<p align="center"><b>Everything an agent needs to run. How it works is up to you.</b></p>

<p align="center">
  <a href="#how-it-fits-together">How it fits together</a> ·
  <a href="#outlets-and-plugs">Outlets and Plugs</a> ·
  <a href="#what-exists-today">What exists today</a> ·
  <a href="docs/decisions/README.md">Decisions</a>
</p>

Psyche is a collection of agent systems. The aim is for each part to work on its own so you can take only the ones you need. Today Icarus runs agents on its own, written in Rust, and Pieria, Moirai and Cradle each plug into it. Each of the three works without the other two.

The built-in example, **Psyche Core**, connects the parts into one working agent: the `psyche` command. Run it in a project folder for a full-screen coding session. You can also talk to it line by line, run a single request or drive it from another program.

> [!WARNING]
> **Under construction.** There is no release yet, and formats and commands may still change. [What exists today](#what-exists-today) says how far each part is.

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

<p align="center"><img src="docs/assets/psyche/structure.svg" alt="A dashed box beside the Psyche System is the slot for a core. The Psyche Core is there by default, and you can swap in your own. Inside the system, the agent engines Pieria, Moirai and Cradle run on Icarus. Below them are the foundation engines Mnemosyne, Larnax and RIYA." width="100%"></p>

**Psyche proposes. Core commits.** The engines think and act. The core decides what they may use, checks what comes back and makes it a record. When an engine stops, identity, permissions and records are still there.

| Engine | What it does |
| --- | --- |
| **Icarus** | Runs agents, model calls and tools |
| **Pieria** | Shapes how an agent speaks and behaves |
| **Moirai** | Remembers and understands |
| **Cradle** | Moves the world the agents live in |
| **Mnemosyne** | Keeps and recovers what the core commits |
| **Larnax** | Finds, assembles and pins the right method for a job |
| **RIYA** | Carries each call to the model and account the core chose, and brings back the answer and what was used |

<sub>*RIYA stands for Routing Intelligence, Yielding Access.*</sub>

Each product has one core. It decides who the agent is, which engines to use, what to allow, what to keep as fact and what to show on screen. The **Core Slot** is the contract for connecting those parts. You will be able to replace Psyche Core with your own core without changing the engines.

## Outlets and Plugs

An **Outlet** is a place to plug in at one moment of an agent's work, such as before it starts or when it calls a tool. A **Plug** is what you put there to make the agent work in your way.

For example, Pieria supplies instructions when a session opens. The [Outlet guide](crates/outlets/README.md) shows how to register and test a Plug and what happens when it misses a deadline.

The core enforces these rules even when no Plug is installed.

- An act that needs a decision and has none is refused.
- A stop ends the work a core holds. No Plug can delay it.
- Every session names its product, its person and its agent. Without a name it does not open.
- When nobody knows whether an outside act finished, it is checked, and it is not repeated without asking.

## What belongs here

One question decides: would another product need it just as it is? If so, it belongs to Psyche. If not, it belongs to the product.

Psyche keeps a session going. Conversations, goals, workers, accounts, apps and the use of several computers belong to the product. When a product needs something Psyche lacks, Psyche gains it in a form that every product can use.

## What exists today

[What does not run yet](docs/development/not-running-yet.md) lists the builds and checks that still need work.

| Part | Today |
| --- | --- |
| **Icarus** | Runs as Rust crates. [`crates/runtime/`](crates/runtime/README.md) drives conversations and engine work, with the loop, the journal, permissions, model calls and tools in crates beside it. |
| **Pieria** | [`crates/behavior/`](crates/behavior/README.md) compiles product definitions into instructions and supplies context through Icarus Outlets. |
| **Moirai** | [`crates/cognition/`](crates/cognition/README.md) learns from ended conversations and recalls in later ones, as a Plug and a worker for Icarus. It also holds the ontology rules and the packing of memories. |
| **Cradle** | [`crates/world/`](crates/world/README.md) moves meetings and days of characters forward, as a worker for Icarus. |
| **Mnemosyne** | [`crates/storage/`](crates/storage/README.md) holds recovery code, the database schema, migrations, large file store and the [build for the bundled PostgreSQL server](crates/storage/postgres/server/README.md) |
| **Larnax** | [`crates/method/`](crates/method/README.md) selects reviewed methods and pins the chosen version for a run. |
| **RIYA** | The [built-in gateway](model-gateway/README.md) calls providers and signed-in subscriptions directly. Turn it on with `PSYCHE_GATEWAY`. The default, `external`, sends OpenAI Responses or Anthropic Messages requests to the endpoint you set. |
| **Psyche Core** | [`apps/psyche-core/`](apps/psyche-core/README.md) provides the `psyche` command. |
| **Terminal** | The [Psyche Terminal guide](terminal/README.md) covers `psyche-terminal`, the full-screen interface for Psyche Core. |

## Why it is built this way

- [What the core commits and how the engines divide work](docs/decisions/0005-psyche-proposes-core-commits.md)
- [Where a product begins](docs/decisions/0006-lina-is-built-on-psyche.md)
- [How contract versions are numbered](docs/decisions/0007-release-number-names-the-contract.md)
- [One licence for the whole repository](docs/decisions/0009-agpl-dual-license-and-cla.md)

*Psyche* is the Greek word for soul. It is also the word for butterfly.

## Licence

Copyright (c) 2026 LINA

Everything here that is Psyche's own, including Psyche Core, is available under the [GNU Affero General Public License v3.0 only](LICENSE) (AGPL-3.0-only). If you distribute it or let others use a modified version over a network, the AGPL requires you to offer them its source.

If those terms do not fit your product, you need a separate **commercial licence** from the copyright holder. [Open an issue](https://github.com/thisisjun786/psyche/issues/new) to ask for one, without confidential details.

Third-party material keeps its own terms. See [licences and notices](docs/licenses.md).

To contribute, sign the [Contributor License Agreement](CLA.md) with one comment on your first pull request. It lets the project offer both licences.
