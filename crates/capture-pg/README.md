<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Captures in PostgreSQL

`PgCapture` is the PostgreSQL store for [`psys-capture`](../capture/README.md). The
tables belong to [Mnemosyne](../storage/README.md) and stand in the schema
`psyche_capture`, from [the capture folder](../storage/migrations/capture).

Pass a pool from [`psys_storage::pg::pool`](../storage/src/pg.rs), the owner and the large-file store to
`PgCapture::open`. It installs the tables, so open it only once the person has turned
capture on. The login of the pool owns the tables. A store is bound to one product
and one person, and every agent of that person reads the same originals.

- **Screenshots and recordings first.** Save them through `files()`, which implements
  `psys_outlets::store::Files`, then `put` the original that names them, and drop the
  returned hold last. `put` refuses a file that the store lacks. Use the same
  `LargeFiles` as the backup, which copies every file an original names.
- **A batch is kept whole or not at all,** with its coverage.
- **A recorder's cursor** moves with the batch that it belongs to. A batch from an older cursor is
  refused.
- **What is new** has a number that only grows, in the order of the commits. `arrived` returns what
  came after one, and a memory learns from that.
- **Finding.** There are indexes by time, app and site. `words` compares the text, the
  title and the address as written, from the latest original back, without an index of
  its own. Add a span, an app or a site to search many years quickly.
- **Long text** is compressed by PostgreSQL itself (TOAST).
- **Deleting** removes the rows. One row holds all there is of an original, so a plain
  `DELETE FROM psyche_capture.originals` does the same. Later
  backups leave its files out, and one that nothing else names is removed from the
  large-file store [after a week](../storage/README.md#large-files).

A backup holds the tables as soon as they have a row, and a restore brings them back
with their files.

The tests need an empty PostgreSQL 18 on which they can create databases:

```sh
PSYCHE_CAPTURE_TEST_URL="host=127.0.0.1 user=postgres dbname=postgres" \
  cargo test --locked -p psys-capture-pg -- --ignored
```
