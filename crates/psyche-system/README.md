<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Psyche System

`psyche-system` brings the core slot and every module of
[Psyche](../../README.md) that has code into one dependency. Write your own core on top of it.
It is an alpha: any `0.0.1-alpha` release may change the contract, so pin the
exact version.

```toml
[dependencies]
psyche-system = "=0.0.1-alpha.1"
```

| Module | Package | What it does |
| --- | --- | --- |
| `types`, `outlets`, `permission`, `contract`, `kit`, `backend` | `psys-types`, `psys-outlets`, `psys-permission`, `psys-contract`, `psys-kit`, `psys-backend` | The **Core Slot**: shared data, Outlets and Plugs, permission checks, product declarations, the assembly kit, and the shared clock, the ledger of deliveries and the approval relay |
| `git_sync` | `psys-git-sync` | Part of the Core Slot: keeps branches in step with another Git host and merges there on exact checks |
| `phoebe` | `psys-fleet` | **Phoebe**: a hub, the workers that connect to it, and the leases of their jobs |
| `icarus` | `psys-runtime` | **Icarus** runs sessions, model calls, tools and child sessions |
| `daedalus` | `psys-harness` | **Daedalus** keeps the steps of a goal, what comes next and what proves it |
| `session_journal` | `psys-session-journal` | The session journal that Icarus writes |
| `lachesis` | `psys-behavior` | **Lachesis** turns an agent's definition into instructions |
| `atropos` | `psys-cognition` | **Atropos** records and recalls memories |
| `clotho` | `psys-world` | **Clotho** runs the field agents live and work in: spaces that watch for change, a simulated village and a room for advice |
| `mnemosyne` | `psys-storage` | **Mnemosyne** keeps the database schemas, the Git server, backups and large files |
| `theia::capture` | `psys-capture` | **Theia**: the originals of what was on a screen or heard, and the contract of their store |
| `tethys::channel` | `psys-channel` | **Tethys**: the contract for the messengers and mail an agent talks through |
| `tethys::channel_telegram`, `tethys::channel_mail` | `psys-channel-telegram`, `psys-channel-mail` | Telegram, and mail that is sent over SMTP and looked up in the Sent folder |
| `ledger_pg` | `psys-ledger-pg` | The PostgreSQL adapter for the one ledger, its receipts and withdrawals |
| `session_journal_pg` | `psys-session-journal-pg` | The PostgreSQL store of the conversations |
| `fleet_pg` | `psys-fleet-pg` | The PostgreSQL ledger of Phoebe's hub |
| `corpus` | `psys-corpus` | **Mnemosyne** collects what agents did and how people took it, to teach models later |
| `tethys::ingest` | `psys-ingest` | The half of **Tethys** that reads messages in and never sends |
| `connector_runner` | `psys-connector-runner` | Runs a connector program that the owner installed |
| `themis` | `psys-method` | **Themis** selects reviewed methods and pins their versions. It starts empty |
| `packs::coding`, `packs::general` | `psys-pack-coding`, `psys-pack-general` | The official packs of methods, behind the features `pack-coding` and `pack-general` |
| `theia::surface` | `psys-surface` | **Theia**: the contract for seeing and operating a screen. The feature `surface-browser` adds `theia::surface_browser` from `psys-surface-browser` for browser pages, and `surface-desktop` adds `theia::surface_desktop` from `psys-surface-desktop` for the windows of a desktop |
| `rhea` | `psys-model` | **Rhea** carries model calls to the provider and account the core chose |

The names of `0.0.1-alpha.1` still work and go away in `0.1.0`. `pieria`, `moirai`,
`larnax` and `riya` open `lachesis`, `atropos`, `themis` and `rhea`, `cradle` opens
`clotho`, and `record` opens `session_journal`. `fleet` is also `phoebe`.

Each module is the whole package under a shorter name, so its own guide applies.
Depend on a single `psys-*` package instead when you need only that part. Worker
programs, the PostgreSQL stores for captures, for read messages and for `corpus`, and the
parts of memory search stay separate: `psys-tools`, `psys-capture-pg`, `psys-ingest-pg`,
`psys-corpus-pg`, `psys-recall-pg` and `psys-embed`.

```rust
use psyche_system::{
    lachesis::Definition,
    themis::{Library, pack::Packs},
};

// No pack, no methods. A product names the ones it wants.
assert!(Library::default().catalog("").is_empty());
let packs = Packs::choose(&[&psys_pack_coding::PACK], ["coding"])?;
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

With the feature `pack-coding` the same pack is `psyche_system::packs::coding::PACK`.

[`tests/harbor.rs`](tests/harbor.rs) builds a small core with seven modules
and runs two conversations. The same core borrows habits, contact limits, quiet
hours and open questions from Lachesis in
[`tests/harbor/conduct.rs`](tests/harbor/conduct.rs). The built-in core with a command line is
[`psys`](../../apps/psyche-core/README.md). This package does not depend on it.

```sh
cargo test --locked -p psyche-system
```
