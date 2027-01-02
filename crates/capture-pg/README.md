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
- **Deleting** by ID, time range or SQL also removes the browser link and
  releases that capture's picture holder. Other holders keep their own references.
  Later backups leave unreferenced files out, and ordinary cleanup removes them from the
  large-file store [after a week](../storage/README.md#large-files).

When the owner enables capture of the browser or the desktop tool, Core uses `put_browser` to record the
journal and the messages behind each look in `psyche_browser.links`. An explicit
message withdrawal removes these originals and releases their screenshot references
in the same transaction. Each capture has its own holder in the file catalog.
The last holder removes the bytes. A failed file removal stays pending for retry.
Recorder output and references in text never create links. Older originals without
a link remain independent.

A backup holds the tables as soon as they have a row. A restore reapplies later
withdrawals before making the originals available.

The tests need an empty PostgreSQL 18 on which they can create databases:

```sh
PSYCHE_CAPTURE_TEST_URL="host=127.0.0.1 user=postgres dbname=postgres" \
  cargo test --locked -p psys-capture-pg -- --ignored
```
