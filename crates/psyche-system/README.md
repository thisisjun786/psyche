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
| `types`, `outlets`, `permission`, `contract`, `kit`, `backend` | `psys-types`, `psys-outlets`, `psys-permission`, `psys-contract`, `psys-kit`, `psys-backend` | The **Core Slot**: shared data, Outlets and Plugs, permission checks, product declarations, the assembly kit, and the shared clock, messenger channels and approval relay |
| `fleet` | `psys-fleet` | **Phoebe**: a hub, the workers that connect to it, and the leases of their jobs |
| `icarus` | `psys-runtime` | **Icarus** runs sessions, model calls, tools and child sessions |
| `record` | `psys-record` | The session journal that Icarus writes |
| `pieria` | `psys-behavior` | **Lachesis** turns an agent's definition into instructions |
| `moirai` | `psys-cognition` | **Atropos** records and recalls memories |
| `clotho` | `psys-world` | **Clotho** runs the field agents live and work in: spaces that watch for change, a simulated village and a room for advice |
| `mnemosyne` | `psys-storage` | **Mnemosyne** keeps the database schemas, backups and large files |
| `larnax` | `psys-method` | **Themis** selects reviewed methods and pins their versions |
| `theia::surface` | `psys-surface` | **Theia**: the contract for seeing and operating a screen. The feature `surface-browser` adds `theia::surface_browser` from `psys-surface-browser` for browser pages |
| `riya` | `psys-model` | **Rhea** carries model calls to the provider and account the core chose |

`pieria`, `moirai`, `larnax` and `riya` are the old names of Lachesis, Atropos, Themis
and Rhea, and `cradle` is an alias of `clotho`. The new names come with the
[code migration](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#package-names), and the old ones stay until `0.1.0`.

Each module is the whole package under a shorter name, so its own guide applies.
Depend on a single `psys-*` package instead when you need only that part. Worker
programs and PostgreSQL adapters stay separate: `psys-tools`, `psys-seat-pg`,
`psys-recall-pg` and `psys-embed`.

```rust
use psyche_system::{larnax::Library, pieria::Definition};

let methods = Library::default();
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
# Ok::<(), psyche_system::pieria::Invalid>(())
```

[`tests/harbor.rs`](tests/harbor.rs) builds a small core with seven modules
and runs two conversations. The same core borrows habits, contact limits, quiet
hours and open questions from Lachesis in
[`tests/harbor/conduct.rs`](tests/harbor/conduct.rs). The built-in core with a command line is
[`psys`](../../apps/psyche-core/README.md). This package does not depend on it.

```sh
cargo test --locked -p psyche-system
```
