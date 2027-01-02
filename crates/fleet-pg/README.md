<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# The hub's ledger in PostgreSQL

`psys-fleet-pg` keeps the ledger of a [hub and its workers](../fleet/README.md) in the
schema `psyche_fleet`. It belongs to Phoebe. The tables and their
[migrations](../storage/migrations/fleet) belong to [Mnemosyne](../storage/README.md).
It can share a database with the [ledger of the agents](../seat-pg/README.md) and needs
nothing from it.

`FleetLedger::open` brings the tables up to this version. Pass the result to
`psys_fleet::hub::Hub::new`. One database can hold several hubs, each under its own name.
`FleetLedger::adopt` takes over what `SqliteLedger::contents` read from a hub that kept a file
until now. `psyche fleet` uses both once [`PSYCHE_SEAT_POSTGRES`](../../apps/psyche-core/README.md#work-on-several-computers) is set.

| The product's own record of a job | Use |
| --- | --- |
| Commits with every transition, also one that a worker caused | `FleetLedger::with_journal` |
| Is part of a transaction the product has open, such as an accepted goal | `install` once, then `apply_in` |
| Is in another database | [`Hub::deliver`](../fleet/README.md#keep-the-hosts-journal-in-step) |

The first two hold the hub's row lock until the commit. A backup leaves this schema out,
because a restored lease could give out a fencing number twice. After a restore the hub
starts empty and its computers join again.

The tests need a PostgreSQL 18 on which they can create databases:

```sh
PGHOST=127.0.0.1 PGUSER=postgres PGDATABASE=postgres \
  cargo test --locked -p psys-fleet-pg -- --ignored
```
