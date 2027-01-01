<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# PostgreSQL store for the training collection

Keeps what [`psys-corpus`](../corpus/README.md) collects in the schema `psyche_corpus`,
in the same database as the ledger. The tables belong to
[Mnemosyne](../storage/README.md) ([migrations](../storage/migrations/corpus)).

| Table | Contents |
| --- | --- |
| `scopes` | The product, person and agent that the work belongs to |
| `blobs` | Text stored nowhere else, one row for the same content |
| `episodes` | One conversation, delegated task or engine step, with its lineage |
| `steps` | What happened in it. A model call, a judgment, an embedding and a ranking cannot go in without `route` and `model` |
| `refs` | Addresses of originals. There is no foreign key to another schema |
| `signals` | How people took it, with a rating if the product asks for one |
| `datasets` | What was taken out, when and by which rules, with the format and the count and SHA-256 of each file |

Nothing expires and nothing is deleted in cascade.

## Write

`PgCorpus::new(config)` is for the owner of the database. It opens one connection of its
own at the first use and brings the tables up to date. A host that opens it on a database
that is down loses nothing but the collection.

To let another login write, call `Archive::grant(role)` once as the owner and use
`PgCorpus::granted(config)` there. That login adds rows and can never read one back: row
security has no policy for reading, and `reached` tells only the last number. A superuser,
a login with `BYPASSRLS` and the owner are refused, because PostgreSQL cannot hold them
back.

## Read, as the owner

`Archive::open(&config)` takes rows out and deletes them. Keep it out of any program that
runs an agent. [`check_projections.py`](../../scripts/ci/check_projections.py) fails when SQL outside
this package and the recovery of Mnemosyne names the schema.

- `export(criteria, originals)` changes nothing.
- `bundle(name, format, criteria, originals, folder)` puts the
  [files for training](../corpus/README.md#files-for-training) there and then notes their format, criteria,
  counts and checksums under the next version of that name. It always leaves out answers
  that may teach no other model. A kept text that no longer has its hash stays out as
  `altered`.
- `freeze(name, criteria, export)` notes the criteria, counts and fingerprint under the next version
  of that name. The examples themselves are not stored again.
- `forget_owner` deletes everything of one owner, and `forget_root` one lineage with the tasks
  and replays below it. Text that somebody else still uses stays. A journal that still
  exists is collected again, so delete it first or set `PSYCHE_CORPUS=off`.

A backup holds the seven tables and a restore brings them back.

## Test

The tests need a disposable PostgreSQL. They create databases of their own.

```sh
PSYCHE_RECOVERY_TEST_URL="host=127.0.0.1 user=postgres dbname=postgres" \
  cargo test -p psys-corpus-pg --test corpus -- --ignored
```
