# psys-session-journal-pg

The conversations of an installation in PostgreSQL. This is the default store
of Psyche, and the only original of what was said. It implements the `Journals`
port of [`psys-session-journal`](../record/README.md), so writing, listing,
resuming, forking, looking back, locking and deleting work as they do on files.
Files remain the light mode for a program without a database.

```no_run
use psys_session_journal_pg::PgJournals;

# fn open() -> Result<(), psys_outlets::store::StoreError> {
let config = "host=/run/postgresql dbname=psyche".parse().unwrap();
let journals = PgJournals::open(config, "installation-1", "/var/lib/psyche/sessions", None)?;
let moved = journals.import_files()?;
println!("{} conversations came in from files", moved.sessions);
let sessions = journals.sessions();
# Ok(())
# }
```

`open` brings the `psyche_session` tables up to this version. The second
argument names the installation for good. Several can share a database.
Attached files stay in the folder or go to a library, as described for
[files of a conversation](../record/README.md#files-of-a-conversation). The last
argument keeps something alive for as long as the store is used, such as a
database server that the program started. The calls block the calling thread
and may be made inside an async executor.

## Tables

[`001.sql`](../storage/migrations/session/001.sql) makes two tables.
`psyche_session.sessions` has one row for each conversation, with its title and
the number of its last line. `psyche_session.lines` has one row for each journal
line, kept byte for byte. PostgreSQL compresses long ones by itself.

Row security shows a connection one owner of one installation at a time. An unset
owner sees nothing. A superuser or a role with `BYPASSRLS` is not bound by it.

## One writer

A session that is open for writing holds an advisory lock on a connection of its
own. A second writer gets `Taken`. If the connection is lost, the lock goes with
it, and the next writer raises the fence of the session. The earlier writer is
then refused, even if it is still running. An append is one transaction. If
its outcome is unknown, the writer stops with `Unsure` and the session has to be
opened again, which shows what was saved.

Forks, purges and deletions of one owner take turns, so no fork can publish a
copy of words that were deleted while it was made.

## Conversations that were files

`import_files` moves the file journals of the folder in with their titles. A file
is renamed to `.jsonl.imported` once its lines are saved, and never deleted.
Calling it again goes on where it stopped. A damaged file, one from a newer
version and one that differs from a session of the same name here stay as they
are and are returned in `kept`. Two programs can import the same folder at once.
While an earlier version still has a conversation open, the call waits for a few
seconds and then fails with `Taken`.

## Deleting, and restoring a backup

`Sessions::clear` empties chosen messages in every fork. Their lines and numbers
stay, so summaries, positions and receipts keep their order.
See [deleting messages](../record/README.md#deleting-messages).

A backup holds both tables, and `psys-storage` restores them with the ledger to
the same moment. A message that was deleted after the backup comes back with it
([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)).

## Verification

The tests run one story against this store and against files. They need a local
PostgreSQL server and make databases of their own:

```sh
PSYCHE_RECOVERY_TEST_URL="host=127.0.0.1 user=postgres dbname=postgres" \
  cargo test -p psys-session-journal-pg --test postgres -- --ignored
```
