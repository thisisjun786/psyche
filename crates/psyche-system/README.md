<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Psyche System

`psyche-system` is [Psyche](../../README.md) in one dependency. Without a feature it is the
smallest core: the Core Slot, and Icarus with its journal. Turn on each module you
want and write your own core on top of it. It is an alpha: any `0.0.1-alpha` release may
change the contract, so pin the exact version.

**From crates.io.** `0.0.1-alpha.1` has no features and brings the modules it has. It uses the
[older names](#older-names), and the other parts of this page come with the next release. Cargo
refuses a feature with this version.

```toml
[dependencies]
psyche-system = "=0.0.1-alpha.1"
```

**From this repository, and from the next release on.** Name each part that you want. This is
what the rest of this page describes. `Cargo.lock` keeps the commit that you tested.

```toml
[dependencies.psyche-system]
git = "https://github.com/thisisjun786/psyche"
features = ["behavior", "cognition", "model", "tools"]
```

## Always there

| Path | Package | What it does |
| --- | --- | --- |
| `types`, `outlets`, `permission`, `contract`, `kit`, `backend` | `psys-types`, `psys-outlets`, `psys-permission`, `psys-contract`, `psys-kit`, `psys-backend` | The **Core Slot**: shared data, Outlets and Plugs, permission checks, product declarations, the assembly kit, and the shared clock and approval relay |
| `icarus`, `session_journal` | `psys-runtime`, `psys-session-journal` | **Icarus** runs sessions, model calls and child sessions, and writes their journal |

This is enough to start a session with your own model, talk, stop and go on after a
restart ([`tests/bare.rs`](tests/bare.rs)). The gate still asks before a command that would wipe
the computer.

## Features

A feature is named by role, which is the package name without `psys-`. A path is named by
module, and the two halves of Tethys and Theia stand below theirs.

| Feature | Path | What it adds |
| --- | --- | --- |
| `host` | `outlets::host` | Drives one session over the public JSONL pipe, for a core that speaks it itself |
| `tools` | `tools`, and in `kit` the modules `slots`, `code_mode`, `outline` and the binding of workers | The file, shell and web tools of Icarus, their list for a model and the protocol of `psyche-worker`. Also the client of external tool servers |
| `harness` | `daedalus` | **Daedalus** keeps the steps of a goal, what comes next and what proves it |
| `git-sync` | `git_sync` | Keeps branches in step with another Git host and merges there on exact checks |
| `behavior` | `lachesis` | **Lachesis** turns an agent's definition into instructions |
| `cognition` | `atropos` | **Atropos** records and recalls memories |
| `world` | `clotho` | **Clotho** runs the field agents live and work in: spaces that watch for change, a simulated village and a room for advice |
| `storage` | `mnemosyne` | **Mnemosyne** keeps the database schemas, the Git server, backups and large files |
| `corpus` | `corpus` | **Mnemosyne** collects what agents did and how people took it, to teach models later |
| `method` | `themis` | **Themis** selects reviewed methods and pins their versions. It starts empty |
| `pack-coding`, `pack-general` | `packs::coding`, `packs::general` | The official packs of methods. Each brings `method` |
| `model` | `rhea` | **Rhea** carries model calls to the provider and account the core chose |
| `model-relay` | `model_relay` | Lends the model calls of Rhea to worker computers. Brings `model` |
| `embed` | `embed` | Embedding and reranking models of Rhea on this computer |
| `surface` | `theia::surface` | **Theia**: the contract for seeing and operating a screen |
| `surface-browser` | `theia::surface_browser` | Browser pages over the DevTools protocol. Brings `surface` |
| `surface-desktop` | `theia::surface_desktop` | The windows of a Mac, through a signed app of the product. Brings `surface` |
| `capture` | `theia::capture` | The originals of what was on a screen or heard, and the contract of their store. Brings `connector-runner` |
| `fleet` | `phoebe` | **Phoebe**: a hub, the workers that connect to it, and the leases of their jobs. Brings `fleet-ledger` |
| `fleet-ledger` | `phoebe::{ledger, records, key}` | Only the records of Phoebe's jobs and the rules for them, for a core with a store of its own. No server, no worker and no SQLite |
| `channel` | `tethys::channel`, `backend::channel`, `backend::delivery` | **Tethys**: the contract for the messengers and mail an agent talks through, and the ledger of deliveries |
| `channel-telegram`, `channel-mail` | `tethys::channel_telegram`, `tethys::channel_mail` | Telegram, and mail that is sent over SMTP and looked up in the Sent folder. Each brings `channel` |
| `ingest` | `tethys::ingest` | The half of Tethys that reads messages in and never sends. Brings `connector-runner` |
| `connector-runner` | `connector_runner` | Runs a connector program that the owner installed |
| `full` | | Everything in both tables |

### PostgreSQL

Every adapter follows one rule. Its feature and its path are the name of its package, it
stands at the top, and it brings `storage` and the contract it serves. `pg` turns on all seven.

| Feature | Path | What it stores | Brings |
| --- | --- | --- | --- |
| `ledger-pg` | `ledger_pg` | The one ledger, its receipts and withdrawals | `storage` |
| `session-journal-pg` | `session_journal_pg` | The conversations | `storage` |
| `ingest-pg` | `ingest_pg` | The originals of messages that were read in | `storage`, `ingest` |
| `capture-pg` | `capture_pg` | The originals of captures | `storage`, `capture` |
| `corpus-pg` | `corpus_pg` | What is collected to teach models | `storage`, `corpus` |
| `recall-pg` | `recall_pg` | The search index of memories | `storage`, `cognition` |
| `fleet-pg` | `fleet_pg` | The ledger of Phoebe's hub. Add `fleet` to run the hub itself | `storage`, `fleet-ledger` |

`ingest-pg`, `capture-pg` and `recall-pg` take a connection pool. `mnemosyne::pg` makes it and
names its types, so a core needs no PostgreSQL package of its own:

```rust,ignore
use psyche_system::{
    capture_pg::PgCapture,
    mnemosyne::pg::{Config, pool},
    recall_pg::PgView,
};

let config: Config = "host=/run/postgresql user=harbor dbname=harbor".parse()?;
let pool = pool(&config, 4)?;
let captures = PgCapture::open(pool.clone(), &owner, files).await?;
let memories = PgView::new(pool, dims).await?;
```

### Older names

The names of `0.0.1-alpha.1` still work and go away in `0.1.0`. `pieria`, `moirai`,
`larnax` and `riya` open `lachesis`, `atropos`, `themis` and `rhea`, `cradle` opens
`clotho`, and `record` opens `session_journal`. `fleet` is also `phoebe`. Each needs the
feature of its module.

## Use it

Each module is the whole package under a shorter name, so its own guide applies.
Cargo builds no program of a dependency, so install `psyche-worker` with
`cargo install psys-tools` in the same version. With the features `behavior` and
`pack-coding`:

```rust
use psyche_system::{
    lachesis::Definition,
    packs::coding,
    themis::{Library, pack::Packs},
};

// No pack, no methods. A product names the ones it wants.
assert!(Library::default().catalog("").is_empty());
let packs = Packs::choose(&[&coding::PACK], ["coding"])?;
let methods = Library::new(&packs)?;
assert!(methods.catalog("coding").iter().any(|method| method.name == "tdd"));

let harbor = Definition {
    product: "Harbor Desk",
    name: "Mara",
    voice: "Address the reader as Skipper.",
    duties: "Check departures.",
    method: "Consult `tides` before suggesting a route.",
    needs: &["tides"],
    rules: "Report local times.",
};
assert!(harbor.compile(&["tides"])?.contains("Skipper"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

[`tests/harbor.rs`](tests/harbor.rs) builds a small core with seven modules
and runs two conversations. The same core borrows habits, contact limits, quiet
hours and open questions from Lachesis in
[`tests/harbor/conduct.rs`](tests/harbor/conduct.rs). The built-in core with a command line is
[`psys`](../../apps/psyche-core/README.md). This package does not depend on it.

```sh
cargo test --locked -p psyche-system                   # the smallest core
cargo test --locked -p psyche-system --features full
python3 scripts/ci/check_umbrella.py --build           # each assembly alone, and the rest without each module
```
