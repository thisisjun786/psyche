# psys-ingest-pg

Keeps what [`psys-ingest`](../ingest/README.md) reads in PostgreSQL. The schema
`psyche_ingest` is one of the three stores of originals of Mnemosyne
([0013](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used)).
[`psys-storage`](../storage/README.md) owns its tables.

```rust,no_run
use psys_connector_runner::Connector;
use psys_ingest::{Account, Program, collect};
use psys_ingest_pg::{PgIngest, Pool};
use psys_storage::large_files::LargeFiles;
use std::sync::Arc;

# async fn example(pool: Pool, files: Arc<LargeFiles>, now_ms: u64) -> Result<(), Box<dyn std::error::Error>> {
let store = PgIngest::open(pool, "ann", files).await?;
let account = Account { connector: "mail".into(), id: "ann@harbor.example".into() };
let connector = Connector::new("/opt/connectors/mail")?.pass_env(["HOME"]);
let mail = Program::new(account, connector, "/var/lib/harbor");
while collect(&mail, &store, now_ms).await?.more {}
# Ok(())
# }
```

| Table | What it holds |
| --- | --- |
| `accounts` | Who reads which mailbox or sign-in, and the cursor |
| `rooms` | Name, whether the room is left out, and the time that was covered |
| `messages` | The ID at the source, when it was sent, and the number of the latest version |
| `versions` | Every state with its text and raw original. A deletion is a version without text |
| `attachments` | Name and type of each file, with its SHA-256 and size in the store for large files |

- **What is new** has a number that only grows, in the order of the commits. `arrived` returns what
  came after one, and a memory learns from that.
- **One round is one transaction** with its cursor. Two rounds of one account wait for
  each other, and the second one from the same cursor is refused.
- **Long text** is compressed by PostgreSQL (TOAST). A file goes to `LargeFiles` before
  its row is written. One that no message or anything else names any more is removed
  [after a week](../storage/README.md#large-files).
- **A zero character** in text becomes U+FFFD, because PostgreSQL holds none.
- **One person at a time.** A store is opened for one holder. The owner of the database
  can use `PgIngest::grant` to let a login read for a person, and row security then
  keeps it from everyone it was not granted. A second grant adds a person, so give each
  one a login of their own to keep them apart.
- **Backup.** The tables and their files are in every backup of the installation once
  there is an account. A restore brings them back with the ledger. Grant logins again
  afterwards. A message that was deleted after the backup returns with it.

The tests need a disposable PostgreSQL 18 with pgvector and the right to create
databases and roles:

```sh
PSYCHE_INGEST_TEST_URL="host=127.0.0.1 user=postgres dbname=postgres" \
  cargo test --locked -p psys-ingest-pg -- --include-ignored
```
