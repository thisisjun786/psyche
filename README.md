<p align="center"><img src="docs/assets/psyche/psyche-system.svg" alt="Psyche System and its seven engines: Icarus, Pieria, Moirai, Cradle, Mnemosyne, Larnax and RIYA" width="100%"></p>

<p align="center"><b>Everything an agent needs to run. How it works is up to you.</b></p>

<p align="center">
  <a href="#how-it-fits-together">How it fits together</a> ·
  <a href="#outlets-and-plugs">Outlets and plugs</a> ·
  <a href="#what-exists-today">What exists today</a> ·
  <a href="docs/decisions/README.md">Decisions</a>
</p>

Psyche is a collection of agent systems. The aim is for each part to work on its own so you can take only the ones you need. Today Icarus runs agents on its own, written in Rust, and Pieria, Moirai and Cradle each plug into it. Each of the three works without the other two. Older parts still depend on the original core.

The built-in example, **Psyche Core**, connects the parts into one working agent: the `psyche` command. You can talk to it line by line, run a single request or drive it from another program. A full-screen terminal app is planned.

> [!WARNING]
> **Under construction.** The code has moved here from [LINA](https://github.com/lina-system/lina), the product it grew up in. There is no release yet, and formats and commands may still change. [What exists today](#what-exists-today) says how far each part is.

## Try it

You need Rust, the address and key of a model gateway, and a checkout of this repository. From its root:

```sh
cargo install --locked --path crates/tools && cargo install --locked --path apps/psyche-core
```

This installs `psyche` and its helper `psyche-worker`. The [guide to Psyche Core](apps/psyche-core/README.md) covers the settings and the first conversation.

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

RIYA stands for *Routing Intelligence, Yielding Access*. It never picks a model or an account by itself. That is for the core to decide.

Each product has one core. It decides who the agent is, which engines to use, what to allow, what to keep as fact and what to show on screen. The **core slot** is the contract for connecting those parts. You will be able to replace Psyche Core with your own core without changing the engines.

## Outlets and plugs

An **outlet** is a place to plug in at one moment of an agent's work, such as before it starts or when it calls a tool. A **plug** is what you put there to make the agent work in your way.

The runtime already has outlets for its own work. We are building the rest: outlets for an agent that has a life, such as the start of its day, a long silence or a change of heart, and one way to register and test every plug.

Safety will not be a plug. With every plug taken out, these must still hold.

- An act that needs a decision and has none is refused.
- A stop ends the work a core holds, and no plug can delay it.
- Every session names its product, its person and its agent. Without a name it does not open.
- When nobody knows whether an outside act finished, it is checked, and it is not repeated without asking.

## What belongs here

One question decides: would another product need it just as it is? If so, it belongs to Psyche. If not, it belongs to the product.

Psyche keeps a session going. Conversations, goals, workers, accounts, apps and the use of several computers belong to the product. LINA is one such product, and it is not a special case: when it needs something Psyche lacks, Psyche gains it in a form that every product can use.

## What exists today

[What does not run yet](docs/development/not-running-yet.md) lists the builds and checks that still need work.

| Part | Today |
| --- | --- |
| **Icarus** | Runs as Rust crates. [`crates/runtime/`](crates/runtime/README.md) drives conversations and engine work, with the loop, the journal, permissions, model calls and tools in crates beside it. The older TypeScript runtime that LINA uses is in [`agent-runtime/`](agent-runtime/README.md). Its checks do not run in this repository's CI yet |
| **Pieria** | [`crates/behavior/`](crates/behavior/) compiles agent instructions from product definitions and holds the [three base prompts](crates/behavior/base/) used by LINA. It plugs into Icarus |
| **Moirai** | [`crates/cognition/`](crates/cognition/README.md) learns from ended conversations and recalls in later ones, as a plug and a worker for Icarus. It also holds the trust ranking, the ontology rules and the packing of memories. The older database-backed interpretation lives beside the crate and still uses core |
| **Cradle** | [`crates/world/`](crates/world/README.md) moves meetings and days of characters forward, as a worker for Icarus. The older simulation beside it still uses core |
| **Mnemosyne** | [`crates/storage/`](crates/storage/README.md) holds recovery code, the database schema, migrations, large file store and the [build for the bundled PostgreSQL server](crates/storage/postgres/server/README.md) |
| **Larnax** | [`crates/method/`](crates/method/README.md) holds the reviewed workflows, kits and skills. Its `crates/method/src/` folder holds the code that selects them |
| **RIYA** | [`model-gateway/`](model-gateway/README.md) describes the planned gateway. For now Psyche connects to Magpie with an address and a key |
| **Psyche Core** | [`apps/psyche-core/`](apps/psyche-core/README.md) is the `psyche` command. It is a first version: the engines do not pass work to each other yet. `core/` holds older parts: memory, World, permission, records, policy, model connections and backup. These parts came from LINA's core. They do not build yet, and some files still mix in what is LINA's |
| **Terminal** | [`terminal/`](terminal/README.md) describes the planned screen for Psyche Core. The agent can have a life and feelings of its own. You will be able to turn either off |

## Why it is built this way

- [What the core commits and how the engines divide work](docs/decisions/0034-psyche-proposes-core-commits.md)
- [Where a product begins](docs/decisions/0035-lina-is-built-on-psyche.md)
- [How contract versions are numbered](docs/decisions/0037-release-number-names-the-contract.md)
- [Where the MIT licence stops](docs/decisions/0038-licence-boundary.md)

*Psyche* is the Greek word for soul. It is also the word for butterfly.

## Licence

The [MIT licence](LICENSE) covers all of LINA's work except `core/` and `apps/psyche-core/`, the directory of **Psyche Core**. Both directories fall under the [Sustainable Use License 1.0](core/LICENSE), except for ten MIT-marked engine files in `core/`. Third-party material keeps its own terms.

Icarus, Moirai, Cradle, the published SQL migrations and the slot where you plug in your own core are MIT licensed. Companies may use Psyche Core, the built-in example and terminal app, internally. Nobody may sell it or offer it as a paid service.

The Gemma and Kimi vocabularies and data of unconfirmed origin are outside the MIT grant. See [licences and notices](docs/licenses.md).
