# Mnemosyne storage

Every PostgreSQL table of Psyche, and the `psys-storage` crate: product tables, recovery, the large-file store and the one HTTP client. The [README](README.md) lists the parts, and [store.md](../../docs/store.md) describes the original store under `postgres/migrations/`.

For a change to that original store, follow `.agents/skills/store-migration/SKILL.md`. This guide does not repeat its steps.

## Where to look

| Task | Path |
| --- | --- |
| Tables of the seat, of recall and of [captures](../capture-pg/README.md) | `crates/storage/migrations/`, installed by `crates/storage/src/schema.rs` |
| Messages that were read in (`psyche_ingest`) | `crates/storage/migrations/ingest/`, used by `crates/ingest-pg/` |
| Tables that a product registers | `crates/storage/src/products.rs` |
| Withdrawal and the checkpoint after it | `crates/storage/migrations/withdraw.sql`, `crates/storage/src/wal.rs` |
| Large files in a folder or S3, their holders, signed addresses and the input cache | `crates/storage/src/large_files.rs`, `crates/storage/src/large_files/`, `crates/storage/migrations/files/` |
| Moving a job between computers | `crates/storage/src/transport.rs` |
| Repositories, issues, pull requests and checks of an installation | `crates/storage/src/forge/`. Sync with another host is in `crates/git-sync/` |
| HTTP clients | `crates/storage/src/http_client.rs` |
| First start: roles, extensions, row security | `crates/storage/postgres/initdb/10-original-store.sh` |
| Image and settings of the database | `crates/storage/postgres/compose.yaml` |
| Start and stop of the PostgreSQL that comes with storage | `crates/storage/src/server.rs` |
| Build of the PostgreSQL that comes with storage | `crates/storage/postgres/server/` |
| Old names and their current ones | `crates/storage/postgres/renames.tsv` |
| Backup, restore, upgrade rehearsal | `crates/storage/src/recovery/` |
| Live recovery tests | `crates/storage/tests/recovery.rs` |

## Conventions

- The crate depends only on `psys-contract`, whose parcel types it carries, and `contracts/module-graph.json` allows it `contracts` only. A type of a core domain does not belong here. The adapter between conversations and the large-file store is in `crates/seat-pg/src/files.rs`.
- To change a table of the seat or of recall, append a file under `crates/storage/migrations/` and to the list in `crates/storage/src/schema.rs`. Installed databases keep a checksum or version of the earlier files, so never edit those.
- No other crate has SQL that creates or alters a table. `forge` has its own tables, which `Forge::prepare` creates.
- **Row security on a new table of the original store.** Since migration `0206` an event trigger adds the agent policy to tables with an `agent_id` column, but only in `talk`, `goals`, `memory`, `world`, `permissions` and `public`. In any other schema, such as `learning`, `channels` or `capture`, call `public.lina_apply_agent_rls` yourself. The `holder` policy is never automatic: call `public.lina_apply_holder_rls`.
- To change a stored function, write it again in a new migration. Start from its latest definition, which may be in a much later file than the first one.
- Gaps in the migration numbers are normal.

## Anti-patterns

- **Editing or deleting a migration that ran.** Stores have it already. `scripts/ci/check_release_migrations.py` compares with the last release tag, so it does not see a change to one merged since.
- **`CASCADE`, `DELETE` or `TRUNCATE` in a migration.** `scripts/ci/check_migration_data.py` refuses them, and any `DROP` that loses data and is not in its reviewed list.
- **A function that touches another domain's tables.** `scripts/ci/check_domain_boundaries.py` reads the latest definition of each function and view in the migrations.
- **Using an old object name.** `scripts/ci/check_old_names.py` takes the names from `crates/storage/postgres/renames.tsv`. It skips the oldest migrations and lists each later one that has to use an old name.
- **Trusting paths in the comments of old migrations.** Some name documents that are gone, and an applied file cannot be corrected. Use [store.md](../../docs/store.md).
- **Changing `crates/storage/postgres/initdb/10-original-store.sh` to fix a running store.** It runs only on the first start of an empty cluster. An existing store needs a migration.
- **Forcing `pg_switch_wal` or deleting WAL to forget sooner.** Recovery can still need it. The README lists [what forgetting leaves behind](README.md#what-forgetting-leaves-behind).

## Commands

The checks are under [Verification](README.md#verification). `cargo test --locked -p psys-storage` needs no database. The recovery and link tests need the services named there.
