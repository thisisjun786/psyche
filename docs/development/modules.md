# Module map

[Psyche](../../README.md) · [Development](README.md)

Psyche has a host layer, Pieria, and two bundles of engines: Moirai for the agent engines and Gaia for the foundation engines. The [Rust workspace](../../Cargo.toml) contains libraries and tools under `crates/` and the built-in application under `apps/psyche-core/`. The package tables follow the current manifests and show which parts of Psyche share each package. Engines and the Core Slot never depend on Psyche Core. See [the licence and separation rules](../decisions/0009-agpl-dual-license-and-cla.md).

## First public release

The packages carry their public names and version `0.0.1-alpha.1`. Nothing is on crates.io yet, so build the [local commands](../../README.md#try-it) from this checkout.

| To get | Package |
| --- | --- |
| The core slot and all seven engines in one dependency | `psyche-system` |
| The command line with its terminal app | `psys` for `psyche`, `psyche-terminal` and the short name `psys`, and `psys-tools` of the same version for the `psyche-worker` they need |
| A single engine or part | Its own `psys-*` package from the tables below |

`psys-second-core` and `psys-mock-gateway` serve tests and set `publish = false`.

1. Just before release, record the GitHub and crates.io checks for each proposed name and the trademark review in each target country. Include RIYA and potential confusion with Psyche Network and SnoutData Psyche. An available name is not a reservation.
2. Change a package name, its binary targets, the installation instructions and this table together. A Git dependency blocks publication. Avoid the `-sys` suffix, which usually indicates a native library binding.
3. Release the working packages together in the [printed order](versioning.md#making-a-release). Never publish placeholders to reserve names. In a clean environment, install the CLI, add the main and individual library packages to a sample project and exercise a real feature of each.

## Engines

The names are those of [Brand v1.1](../decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names). Screens and commands use them, and commands also accept the older ones. The third column is the name that code uses now. Stored records keep the older ones. The folders are current.

| Part | Name | In code today | What runs today |
| --- | --- | --- | --- |
| Pieria, the host | **Icarus** | Icarus | Runs sessions, model calls, tools, compaction and child sessions. |
| Moirai, the agent engines | **Lachesis** | Pieria | Compiles product definitions into instructions and supplies context to Icarus. |
| Moirai, the agent engines | **Atropos** | Moirai | Records and recalls memories, tracks sources and ranks evidence in `crates/cognition/src/mind/` and `crates/cognition/src/moirai/`. |
| Moirai, the agent engines | **Clotho** | Clotho, and Cradle in stored records and files | Runs separate spaces under one kernel in `crates/world/src/space/`, among them daily life and drawing through `crates/world/src/life/` and `crates/world/src/draw/`. |
| Gaia, the foundation engines | **Mnemosyne** | Mnemosyne | Owns every database table and migration, including those of products, with backup, restore, withdrawal, the bundled PostgreSQL build and large files. |
| Gaia, the foundation engines | **Larnax** | Larnax | Selects reviewed methods and pins a version for each run. Hosts supply the tools and verify results. |
| Gaia, the foundation engines | **RIYA** | RIYA | The [built-in gateway](../../model-gateway/README.md) in `psys-model` calls OpenAI-compatible providers and signed-in subscriptions. `psys-model-relay` lends them to worker computers. The mock server supplies scripted replies for tests. |

## Layers

| Layer | Packages | May use |
| --- | --- | --- |
| Contracts | `psys-types`, `psys-outlets` | Only a lower contract |
| Engines | `psys-behavior`, `psys-cognition`, `psys-world`, `psys-model`, `psys-storage`, `psys-method` | Contracts, never another engine or the runtime |
| Runtime and adapters | `psys-runtime` with its helper crates, `psys-seat-pg`, `psys-recall-pg`, `psys-embed` | Contracts. The runtime uses no engine. An adapter names the one engine it serves and storage. `psys-seat-pg` also keeps the hub's ledger for `psys-fleet` and the records of `psys-backend` |
| Several computers | `psys-fleet` | No other Psyche package |
| Hub | `psys-model-relay` | Contracts and RIYA in `psys-model` |
| Assembly | `psys-kit`, `psys-backend` | Contracts, the runtime and its helper crates. They name no engine. `psys-backend` uses only the contracts and `psys-permission` |
| Applications | `psys`, `psys-second-core`, `psys-mind-cli` | Everything they assemble |
| Umbrella | `psyche-system` | Contracts, the assembly kit, `psys-fleet`, the runtime and every engine. It only re-exports them, and no other package uses it |

[The layer check](ci.md#the-crates) lists the exact edges of every package.

## Core and product contract

The **Core Slot** is the contract a product core implements to connect the engines. An **Outlet** names a point in a run, such as the arrival of a message. A **Plug** supplies behavior at that point. The core checks proposals and commits records. A Plug cannot grant permission or prevent a stop ([0005](../decisions/0005-psyche-proposes-core-commits.md)).

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Psyche Core | AGPL-3.0-only | Built-in Psyche Core, which assembles the engines and provides `psyche`, its short name `psys` and `psyche-terminal` |
| `psys-kit` | [`crates/kit/`](../../crates/kit/README.md) | Core Slot | AGPL-3.0-only | Assembly any core can use: privacy exclusions, background supervision, engine rights, withdrawal, memory actions, tool binding, and the measurements and job slots of a worker computer |
| `psys-fleet` | [`crates/fleet/`](../../crates/fleet/README.md) | Core Slot | AGPL-3.0-only | Hub, roster and workers on other computers: invitations, keys, leases, late results and confirmed stops |
| `psys-backend` | [`crates/backend/`](../../crates/backend/README.md) | Core Slot | AGPL-3.0-only | Parts any core can use in the background: a scheduler clock, a contract for messengers and mail with a delivery ledger, and an approval relay |
| `psys-second-core` | [`crates/second-core/`](../../crates/second-core/README.md) | Core Slot | AGPL-3.0-only | A small product with its own memory and world. CI runs it without Psyche Core on disk |
| `psyche-system` | [`crates/psyche-system/`](../../crates/psyche-system/README.md) | Core Slot | AGPL-3.0-only | One dependency for the core slot and all seven engines |
| `psys-contract` | [`crates/contract/`](../../crates/contract/README.md) | Core Slot | AGPL-3.0-only | Product declarations including `made_for`, features, agents, world, texts and methods. Also job placement across computers, outbound policies and the parcel that moves a job |
| `psys-outlets` | [`crates/outlets/`](../../crates/outlets/README.md) | Core Slot | AGPL-3.0-only | Outlet and Plug interfaces, private runs, models, session storage and engine commits. Its `requests` feature adds journal replay, request encoding, usage and budget contracts |
| `psys-permission` | [`crates/permission/`](../../crates/permission/README.md) | Core Slot | AGPL-3.0-only | Checks exact outward acts and user decisions against host policy |

Shared schemas and the module graph live in [`contracts/`](../../contracts/README.md). The [Psyche Terminal guide](../../terminal/README.md) covers the `psyche-terminal` command included with Psyche Core.

## Icarus runtime workspace crates

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Icarus | AGPL-3.0-only | Combines the loop, Outlets, journal, permissions and tools. It holds [child sessions](../../crates/runtime/src/children/README.md) and [compaction](../../crates/runtime/src/compact/README.md) |
| `psys-types` | [`crates/types/`](../../crates/types/README.md) | Icarus | AGPL-3.0-only | Shared identities, calls, journal entries, child recovery and model data |
| `psys-loop` | [`crates/loop/`](../../crates/loop/README.md) | Icarus | AGPL-3.0-only | State transitions for run events and host effects |
| `psys-record` | [`crates/record/`](../../crates/record/README.md) | Icarus | AGPL-3.0-only | File-backed session journals, crash recovery and durable approval records |
| `psys-model` | [`crates/model/`](../../crates/model/README.md) | Icarus, RIYA | AGPL-3.0-only | RIYA transport, subscriptions, stream collection, the budget ledger and judgments |
| `psys-model-relay` | [`crates/model-relay/`](../../crates/model-relay/README.md) | RIYA | AGPL-3.0-only | Answers model calls of worker computers on a private network, with short-lived tokens, budgets and receipts |
| `psys-tools` | [`crates/tools/`](../../crates/tools/README.md) | Icarus | AGPL-3.0-only | Tool runner and `psyche-worker` helper |
| `psys-masking` | [`crates/masking/`](../../crates/masking/README.md) | Icarus | AGPL-3.0-only | The default text policy, which passes text through unchanged |

Code that only the runtime uses is a module of `psys-runtime`. Two small packages stay separate for a reason. `psys-loop` builds with `no_std` and takes no external library, which a module could not enforce. `psys-masking` uses no other Psyche package, so any program can take the same default.

## Other engines and adapters

| Package | Folder | Owner | Licence | Purpose |
| --- | --- | --- | --- | --- |
| `psys-behavior` | [`crates/behavior/`](../../crates/behavior/README.md) | Lachesis | AGPL-3.0-only | Lachesis instruction and context Plugs |
| `psys-cognition` | [`crates/cognition/`](../../crates/cognition/README.md) | Atropos | AGPL-3.0-only | Atropos memory ledger, worker, ontology and recall |
| `psys-mind-cli` | [`crates/mind-cli/`](../../crates/mind-cli/README.md) | Atropos | AGPL-3.0-only | The `psyche-mind` command for working with a local memory ledger |
| `psys-recall-pg` | [`crates/recall-pg/`](../../crates/recall-pg/README.md) | Atropos, Mnemosyne | AGPL-3.0-only | PostgreSQL and pgvector recall store for Atropos |
| `psys-embed` | [`crates/embed/`](../../crates/embed/README.md) | Atropos | AGPL-3.0-only | Embedding client for recall indexing |
| `psys-world` | [`crates/world/`](../../crates/world/README.md) | Clotho | AGPL-3.0-only | Clotho kernel for spaces, rooms, simulation and drawing worker |
| `psys-storage` | [`crates/storage/`](../../crates/storage/README.md) | Mnemosyne | AGPL-3.0-only | Mnemosyne storage and recovery, large files, moving a job between computers, and Git sync with merge checks |
| `psys-seat-pg` | [`crates/seat-pg/`](../../crates/seat-pg/README.md) | Mnemosyne | AGPL-3.0-only | PostgreSQL session storage and commit Outlets |
| `psys-method` | [`crates/method/`](../../crates/method/README.md) | Larnax | AGPL-3.0-only | Larnax method selection, package review, kit checks and the design map |
| `psys-mock-gateway` | [`crates/mock-gateway/`](../../crates/mock-gateway/README.md) | RIYA | AGPL-3.0-only | Local HTTP server for deterministic model tests |

## Older parts that stay

These parts predate the current engines. Each still reads stored data or serves a documented setting. Remove one only after its condition holds.

| Part | Who still uses it | Remove it when |
| --- | --- | --- |
| [Migrations of the original store](../store.md#migrations) in `crates/storage/postgres/migrations/` | Stores created before Psyche Core, `crates/storage/tests/upgrade.sh`, and the restore test for dependency tables. No Psyche program contains them, and `tests/ci/test_original_store.py` keeps it so | No such store is left to upgrade or restore. Then move the files to an archive repository together with that rehearsal and the migration checks |
| Short-fact worker, `Moirai` and `Recall` in `crates/cognition/src/moirai/` | `PSYCHE_MIND=off`, the [evaluation baseline](../../apps/psyche-core/README.md#memory-worker) and cores that use memory without Mind | A release has dropped the setting. Keep `Remember` and the readers of saved facts, because Mind uses them |
| Planned simulation, `World` in `crates/world/src/draw/` and `crates/world/src/schedule.rs` | A `cradle.json` that holds an array, and the assembly kit's tests | A release converts such plans to a village. Keep the answer parser and memory checks in that folder, because `Living` uses them |

## Record ownership

The code follows [0005](../decisions/0005-psyche-proposes-core-commits.md) and the boundary of 0012 between Lachesis and Atropos. A shared event belongs to the world engine (Clotho). Atropos keeps facts, the past and what the person likes. Lachesis keeps rules, mood, closeness and the agent's own tastes. The core checks access and provenance, commits each record and passes events on. Storage (Mnemosyne) preserves the resulting data. Stopping simulation leaves identity and work available.

[0012](../decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) sets where these records go next. The names and boundaries are final. The split between Lachesis and Atropos is built in the engines. The records, the three views and their file seat counterpart exist in `psys-outlets`, `psys-seat-pg` and `psys-storage`. Psyche Core still writes the records of its earlier engines until they move over. The kernel for spaces, its first room and the `Voices` port run in `psys-world`.

| Engine | Records it will own |
| --- | --- |
| **Atropos** | Facts, experience, other people's preferences, the factual history of a relationship, sources, corrections and what was forgotten |
| **Lachesis** | Approved rules, outreach, persona, an agent's own tastes, mood, closeness, forms of address and growth |
| **Clotho** | Spaces, their initial setting and the events in them |
| **Mnemosyne** | One canonical ledger, `psyche_seat`, and a rebuildable schema for each of the three agent engines: `psyche_atropos`, `psyche_lachesis` and `psyche_clotho` |

An engine may read another's conclusions through the core as hints. It writes only its own records.
