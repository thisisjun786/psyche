<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Withdrawal and storage

The tables and the withdrawal walk belong to [Mnemosyne](../storage/README.md).
`psys-ledger-pg` reads and writes them for one seat. Migration numbers below are
those in [the seat folder](../storage/migrations/seat).

This package was `psys-seat-pg` in `0.0.1-alpha.1`. That version stays on
crates.io, and later ones come under the new name. The schema is still `psyche_seat`.

## Application journals

The application creates a journal with a random ID and an independent
database-generated token. A folder keeps both in `engines.postgres`.
Reopening requires the pair to match. A new connection after a disconnect
also checks the pair before using the cached seat number. The named-seat
constructor cannot open an application journal.

Move the entire sessions folder with its marker. A copy shares the same
memory. Treat it as a restore and use only one copy. Keep the database and
the folder together in backups. A crash between creating the database
entry and publishing the marker can leave an unused empty journal.

## Taking over from another seat

`take_over` makes a journal that nothing has used yet an exact copy of the
[`Contents`](../outlets/src/seat/contents.rs) of another seat, such as
`FileSeat::contents`. Record numbers, receipts, withdrawals in their order,
generations, give-ups and unfinished claims stay as they were. It works in one
transaction, reads everything back and compares it before the commit. Calling it
again replaces what an interrupted start left. PostgreSQL text holds no zero
character, so a seat with one in an ID or key is refused and nothing is saved.

## Originals of conversations

`files::Originals` connects `Sessions::with_library` to the
[large-file store](../storage/README.md#large-files). It keeps one holder per owner and
session folder. An owner never reads the files of another, and a folder lets go
only of its own.

## Withdrawal

Migration 003 clears `records.body` for each already fallen record. On each
new withdrawal a trigger clears the body using the seat and record number
in the same transaction as the source update. It covers handles opened
before the upgrade. An older client opening schema 3 fails the migration
version check. Upgrade with a role that owns the tables.

This is logical erasure. A new reader or logical table dump sees empty
bodies for fallen records. A transaction with an older snapshot may still
see old rows. PostgreSQL keeps old row versions until VACUUM can reclaim
them. After the commit the seat asks for a checkpoint, on a connection of its
own and without failing the withdrawal. WAL, backups and storage snapshots may
still retain text for longer
([limits](../storage/README.md#what-forgetting-leaves-behind)).
Existing planner statistics may contain samples from before the upgrade.
New body statistics are disabled. No body index is used.

The seat preserves provenance, identifiers, receipts and standing records,
including independent records containing similar text. Icarus handles conversation
journals and forks separately. No physical overwrite is promised.

## Recovery and withdrawal logging

Migration 005 leaves `psyche_seat.recovery` empty. Withdrawals work as
before until Mnemosyne binds the database to one ledger before its first
backup. Each withdrawal locks this table before the seat and checks the
binding again, including on handles opened before enrollment.

On an enrolled database, attach `with_withdrawal_log` to every handle that
can withdraw, including application journals. The callback receives the
ledger UUID as text, the seat name and the root source ID. It must verify
the ledger and durably record the request before returning success. A
missing callback or a failed write prevents the withdrawal from committing.
The callback runs on a blocking thread while the transaction holds its
locks. It must tolerate retries, since a logged request can outlive a
failed or interrupted database commit.

Use `PostgresSeat::migrate` to bring an existing database up to this version
in one transaction, for example right after an update. Opening a seat does the
same. Use `PostgresSeat::prepare` to install the schema on a fresh recovery
target. It leaves the schema empty and refuses a target that already
has a seat or a ledger binding.

## Views of Lachesis and Clotho

`PgProjection` holds one engine's rows of one seat in `psyche_lachesis` or
`psyche_clotho`. Bring an owner up to date with `psys_outlets::projection::sync`,
then read. Drop the schema and open the view again to rebuild it from the seat.

Each engine has its own schema and locks, so a rebuild of one never waits for
another. Row security limits a login without `BYPASSRLS` to the seat and stream
that the transaction names. A database with a newer view refuses to open.

`LedgerReceipts` sends through the withdrawal ledger, which is outside every
backup. A restored backup therefore never repeats a promise. It answers
`Sent::Before` only for one that is known to have arrived, and `Sent::Unconfirmed`
for one that only began. A restore holds nothing else back.

## Schedules, deliveries and approvals

[`backend`](src/backend.rs) keeps the records of [`psys-backend`](../backend/README.md) in
the schema `psyche_backend`. It knows them only as [`rows`](../outlets/src/rows.rs). `PgStore` has a connection of its own, and several programs
can share one store. `PgStore::within` or `TxStore::new` gives the same rows inside a
transaction the product has open, so that a message is recorded exactly if the
product's own change is. Nothing is sent through it before that commit.

One program that owns its database needs no setup, since opening a store installs
the tables. To run with a login that owns nothing, do this once as the owner, after
each update and again on a restored database:

```rust,ignore
PgStore::migrate(owner.clone()).await?;
PgStore::grant(owner, "harbor", "harbor_app").await?;
// The program itself, with its own login:
let store = PgStore::open(app, "harbor", &psys_backend::Restored).await?;
```

Row security limits every login, also the owner, to the store that the connection
or `TxStore` names. A login without a grant for that name sees and changes nothing.
Only superusers and logins with `BYPASSRLS` are outside of this, so `grant` refuses
them. Earlier grants made by hand need `grant` once, too.

`made_from` ties a schedule, delivery, approval or waiting message to a live source
of the seat. Call it before the record is made, or in the same transaction:

```rust,ignore
seat.register_source(&letter).await?;
store.made_from(Subject::Delivery("reply-7"), seat.product_seat_id(), &letter.id).await?;
Deliveries::new(&store).enqueue("reply-7", &message, now).await?;
```

The withdrawal of the source, or of anything that it was made from, removes every row
of these records in its own transaction. Their IDs cannot be used again. A record that
nobody tied to a source stays, so tie each one that repeats a person's words.

A backup holds these records and their sources. It is older than what happened after
it, so the first `open` of each store on a restored database hands the rows to the
`Settle` that the core passed in. `psys_backend::Restored` settles this:

- What was still to be sent becomes `Uncertain`, unless the recovery ledger below can
  tell. `Channels::deliver` then looks for it first, and if the provider cannot tell, a
  person decides.
- Schedules come back as they were. Slots that passed since the backup follow their misfire rule.
- Approvals come back as they were, open or given. Nobody is asked again.

Open the store before the first `TxStore` on a restored database.

A table of this database cannot remember what a restore of this database takes back.
A product that makes backups therefore opens the store with its recovery ledger, in
every program that sends from it:

```rust,ignore
let store = PgStore::open_with_ledger(app, "harbor", &psys_backend::Restored, ledger).await?;
```

Each attempt is then in that ledger too, before it goes out. After a restore, a
successful send since the backup stays `Delivered`. A permanent refusal stays
final and a temporary one keeps its original retry time. A send without a known
outcome stays `Uncertain`, and one that never began can go out. This also holds for a delivery that the
backup does not know and the product's restored journal asks for again, or that a
person approves again on a card that came back. IDs of successful sends and permanent refusals stay taken for good.

## Product source references

Migration 006 installs the registry and withdrawal hooks for
[product schemas](../storage/README.md#product-owned-postgresql-schemas).
Use `PostgresSeat::product_seat_id()` and a live source ID as the public
reference. The seat number is local to the installation and confers no
authority. The seat's withdrawal walk also removes registered copies
of each fallen source before commit.
