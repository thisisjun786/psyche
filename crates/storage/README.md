# Storage (Mnemosyne)

> [Psyche modules](../../docs/development/modules.md)

The storage engine owns the PostgreSQL schema, migrations, bootstrap scripts, object-rename metadata and the `psyche-storage` crate.

## Contents

- `src/store.rs`: PostgreSQL connection pool, RLS scoping (`scope`/`within`), `OwnerStore`, `CoreLock`, and generic `Store<E>` (zero dependency on `core`).
- `src/http_client.rs` constructs HTTP clients and installs the TLS provider (aws-lc-rs).
- `src/large_files.rs`: S3-compatible and built-in large-file blob store (`LargeFiles`, signed transfers, GC pinning).
- `postgres/migrations/`: forward-only, immutable SQL migrations (`NNNN_<snake_case>.sql`). Never edit or delete an applied migration.
- `postgres/compose.yaml`: pinned `pgvector/pgvector` image and container configuration for PostgreSQL.
- `postgres/server/`: build and test of the PostgreSQL that comes with storage, for a product that does not connect to one already running ([README](postgres/server/README.md)).
- `postgres/initdb/`: first-start initialization scripts creating the roles and database extensions.
- `postgres/renames.tsv`: map of renamed store objects, from before `0206` and later, to their current names for `data report --before`.

## Recovering a PostgreSQL installation

Use the same seat and product migrations with the bundled or external PostgreSQL.
The core supplies trusted owner connections and keeps the target offline until
`recovery::Plan::restore` succeeds. Use a private directory for each backup.
It contains plaintext and may retain withdrawn material. Keep the independent
ledger directory and the core's latest `Checkpoint` outside every restore set.

1. Create one `Ledger` per installation. Attach
   `seat.with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root))`
   with a clone of the ledger to each writer. Call `Ledger::enroll` before the
   first capture. On restart use `Ledger::open` with the retained checkpoint.
   A damaged or stale ledger blocks recovery. A logged withdrawal survives a
   lost database acknowledgement.
2. Register product tables with `Plan::new` in foreign key order. Supply
   schema-qualified lowercase names and roles for conversations, permissions,
   unfinished work and schedules. Conversation, derived data (including vector
   columns) and file rows identify their source with `seat bigint, source text`.
   Link copies through the seat's `made_from` edges. File rows also carry
   `bucket text` (files or brain), `sha256 text` (lowercase) and `size bigint`.
   Use Original for independent records such as world events. Register only
   canonical tables. Rebuild disposable recall projections from the restored
   records. Never reuse a projection from the previous database.
3. `capture` reads one repeatable snapshot and holds the large-file collection
   guard while streaming referenced local or S3 objects. The manifest also
   seals each owned sequence's position and whether it has been called.
   PostgreSQL sequence reservations can advance during capture, so restored
   numbers may skip ahead. `verify` checks the
   manifest against the separate ledger and reads every part. Prepare a fresh
   database with `PostgresSeat::prepare` and the matching product migrations.
   Restore into a new local file directory. Discard an interrupted target and
   retry in a fresh one. Only one copy of a journal can be active.
4. Route notifications and sends through `Ledger::dispatch` with stable action
   IDs. Every restore pauses both until the core shows the restored permissions
   and dates and records the person's confirmation with `confirm`. Reconcile
   any previously started action before considering a new one.
5. For an upgrade, pass the change to `Plan::upgrade`. It rehearses a new
   backup in a freshly migrated database and runs the change under the source
   locks only after the restored contents match. Keep the rehearsal database
   separate from the source.

`links::Neo4j` uses the Query API of a dedicated graph database. The caller
supplies the authenticated scope and HTTP client. A PostgreSQL fallback tells
the core to schedule a rebuild. After an unconfirmed commit, read back first.

## Verification

- `cargo test --locked -p psyche-storage`
- `python3 scripts/ci/check_release_migrations.py`
- `python3 scripts/ci/check_migration_numbers.py --base origin/main`
- `python3 scripts/ci/check_migration_data.py --base origin/main`
- `python3 scripts/ci/check_domain_boundaries.py`

For live recovery tests use a disposable PostgreSQL with pgvector and database
creation rights. Set `PSYCHE_RECOVERY_TEST_URL` to its connection string and run
`cargo nextest run --locked -p psyche-storage --features postgres-tests`.
For link tests also set `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE` and
`PSYCHE_TEST_NEO4J_QUERY_URL` for an isolated writable Neo4j Query API v2
endpoint, then use `--features neo4j-tests`.
