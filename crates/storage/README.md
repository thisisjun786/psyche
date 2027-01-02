# Storage (Mnemosyne)

> [Psyche modules](../../docs/development/modules.md)

The storage engine owns every PostgreSQL table of an installation: its migrations, the tables that products register, backup and restore, and what a withdrawal removes. It also starts the PostgreSQL that comes with it and stores large files.

## Contents

- `migrations/`: the tables of the [seat](migrations/seat), the [conversations](migrations/session), the views of Atropos ([recall](migrations/recall)), [Lachesis](migrations/lachesis) and [Clotho](migrations/clotho), the [hub's ledger](migrations/fleet), the records of the [shared backend parts](migrations/backend), the [originals of captures](migrations/capture), the [messages that were read in](migrations/ingest), the [collection for training](migrations/corpus), the withdrawal walk (`withdraw.sql`) and the search terms of a memory (`memory_terms.sql`).
- `src/schema.rs`: the one place that installs those tables, on a new database or from any earlier version. `PostgresSeat`, `PgJournals`, `PgView`, `PgCapture`, `PgIngest` and `PgCorpus` call it when they open.
- `src/pg.rs`: how every PostgreSQL adapter connects, begins a transaction and brings its schema up to date.
- `src/products.rs`: [tables that a product registers](#product-owned-postgresql-schemas).
- `src/recovery/`: [backup, restore and upgrade rehearsal](#recovering-a-postgresql-installation).
- `src/wal.rs`: the checkpoint requested after a withdrawal ([limits](#what-forgetting-leaves-behind)).
- `src/http_client.rs` constructs HTTP clients and installs the TLS provider (aws-lc-rs).
- `src/large_files.rs` and `src/large_files/`: [large files](#large-files) by SHA-256 in a local folder or an S3-compatible store, and who holds them (`migrations/files/`).
- `src/transport.rs`: [moves a job](#move-a-job-to-another-computer) with its code, files and session to another computer.
- `src/forge/`: [the Git server](#the-git-server) of an installation, with issues, pull requests, checks and research documents. Sync with another host is in [`psys-git-sync`](../git-sync/README.md).
- `postgres/migrations/`: the published history of the store that predates Psyche Core (`NNNN_<snake_case>.sql`). Psyche does not run it. Its files are immutable, and CI replays them for stores that still use them. Restore reads its dependency tables when a host registers them.
- `postgres/compose.yaml`: pinned `pgvector/pgvector` image and container configuration for PostgreSQL.
- `src/server.rs`: starts, holds and stops the PostgreSQL that comes with storage ([how it works](postgres/server/README.md#run-it)).
- `postgres/server/`: build and test of the PostgreSQL that comes with storage, for a product that does not connect to one already running ([README](postgres/server/README.md)).
- `postgres/initdb/`: first-start script of that original store, which creates its roles and extensions.
- `postgres/renames.tsv`: map of renamed store objects, from before `0206` and later, to their current names.

## The conversations

`psyche_session` holds what was said, line by line, and is the only original of it.
[`psys-session-journal-pg`](../session-journal-pg/README.md) writes it. A backup
includes both tables, and a restore brings them back as they were at that moment,
together with the ledger. What was deleted from a conversation after the
backup returns with it
([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)). A source
that the ledger withdrew leaves its conversation again at the next opening.
No engine may rebuild or drop this schema.

## One ledger and three views

`psyche_seat` is the only original of every record an engine commits, such as a memory,
a correction or an entry of the directory of people. Each agent engine rebuilds one
schema from it:

| Engine | Schema | Opened by |
| --- | --- | --- |
| Atropos | `psyche_atropos`, before migration 013 `psyche_recall` | `psys_recall_pg::PgView` |
| Lachesis | `psyche_lachesis` | `psys_ledger_pg::PgProjection` |
| Clotho | `psyche_clotho` | `psys_ledger_pg::PgProjection` |

`PROJECTIONS` in `src/schema.rs` lists them. A backup leaves them out, a restore
drops them and the next opening builds them again. Add a view there first.
[`check_projections.py`](../../scripts/ci/check_projections.py) fails when the SQL
of one engine names the schema of another.

## The collection for training

`psyche_corpus` stands beside the ledger. Nothing can rebuild it, so a backup holds it
and a restore brings it back. [`psys-corpus-pg`](../corpus-pg/README.md) writes it. It has
only addresses of the ledger and the journals, so a deleted original leaves an empty address
behind and nothing here is deleted with it.

## Product-owned PostgreSQL schemas

A trusted host opens a seat and passes its stable product ID and
[contract declarations](../contract/README.md#product-schemas) to
`products::migrate(&mut owner, "harbor", &contract.schemas)`. Psyche Core does
this for the folder in `PSYCHE_PRODUCT` on `psyche migrate`, `psyche start` and
on a restore target. The owner runs
the seat migrations and manages the product namespaces. Only the host assigns
product IDs (lowercase identifiers up to 63 bytes). A product cannot adopt an
existing schema. Every update must include all previously registered namespaces
for that product. Each namespace has an independent history. Append one statement
per version and keep the exact text of earlier versions for checksum verification.

The runner compiles two SQL forms, `CREATE TABLE items (body text, due timestamptz)`
and `ALTER TABLE items ADD COLUMN title text`. Use lowercase unqualified identifiers
and types `text`, `bigint`, `integer`, `boolean`, `jsonb`, `timestamptz`, `uuid` or
`bytea`. The runner supplies mandatory, immutable provenance columns on every table.

1. Provision a dedicated unprivileged PostgreSQL login per product and seat.
   Keep it free of other grants, memberships and ownership. Call
   `products::bind(&mut owner, "harbor", seat_name, role)` on each installation.
   Use the journal ID for an application journal. Keep owner connections private.
2. On the dedicated login, call `products::scope(&tx, seat.product_seat_id())`
   inside each transaction. The policy checks both the local `app.seat_id` and
   the login's binding. An unset or mismatched scope sees no rows.
3. Write the seat number and the live source ID returned by the core into
   `seat` and `source`. For an outside input use `PostgresSeat::register_source`.
   For a derivative use its `record:<seq>` ID and record all parents through
   `made_from`. The host is responsible for truthful provenance. Withdrawal
   removes every linked row in the seat transaction.

The installation's recovery plan discovers these tables automatically.
On a fresh target rerun the matching product declarations and bind local
logins before opening access. The archive seals the schema, history and
guards with the rows. It cannot grant privileges or supply executable SQL.

A registered table needs no other setup. The same backup, restore and
withdrawal cover it as cover Psyche's own tables. The test
`a_second_product_gets_the_same_backup_restore_and_forgetting` in
[`maintenance.rs`](../../apps/psyche-core/tests/maintenance.rs) proves this
through the `psyche` command with two products that are not Psyche.

## Large files

Conversations, mail, captures, desks, runs and Git repositories keep large files
in one store, and the same content is stored once. Callers see no difference
between the two kinds of store:

| `LargeFiles` | Objects | Uploads and downloads |
| --- | --- | --- |
| `built_in(root)` | One file named by its SHA-256 in the folder `files`, written in `partial` until it is complete | Signed by `Transfers`, served by its router |
| `new(address, region, key, secret)` | An S3-compatible bucket | Signed for the bucket itself |

- **Streaming.** `add` and `open` move pieces of 64 KiB, so memory does not grow
  with the file. A file holds at most 5 GiB. The last piece of a download comes
  only if size and SHA-256 match, so a damaged file ends with an error.
- **File first, row second.** `large_files::catalog::Catalog` records the holder of
  a file in `psyche_files.objects` once the complete file is in the store. An
  interrupted upload leaves no row. A file is read by the owner that holds it.
- **Letting go.** `Catalog::keep` releases what a holder no longer names.
  `Plan::collect` removes an object that nobody has held for seven days. Rows of
  registered products protect what they point to. A file that is held has no expiry.
- **Backup.** The recovery plan finds the table by itself. A set contains every
  object that a row names.
- **Signed addresses.** `large_files::transfer::Transfers` signs one object, size,
  type and direction for an hour. The router answers ranges with 206 once the whole
  file has matched its SHA-256, which it reads again only after a change, and sends
  `nosniff` and a `sandbox` policy, so a stored page cannot act as the host.
  The host mounts the router and decides who gets an address. `Transfers::reached`
  takes the name and the tunnel by which a client came, and `transfer::open` and
  `transfer::send` are its side. The [Git server](#the-git-server) mounts it.
- **Inputs of a job.** `large_files::input::InputCache` gives a worker a stream or a
  staged file. Jobs that ask together share one download. The least recently used
  file makes room, never one in use. `psyche fleet`
  brings the files of a job this way.

### Large files in Git

With `Forge::with_large_files(catalog, threshold)` a worktree commits a pointer in
place of each file above the threshold. That is 8 MiB unless
`Threshold::mebibytes` sets 1 to 14:

```text
large-file 1
sha256 <64 hexadecimal digits>
size <bytes>
```

`read`, `show` and `clone_into` return the file itself. A push uploads the files
first and is refused if one is missing. Files that are read and written on the
[Git server](#the-git-server) follow the same rule, up to 100 MiB at once.

An ordinary Git client gets the pointer. In a folder that `forge::folder::prepare`
set up, Git runs `forge::folder::filter` in the program of the host instead. The
person or job works with the file, and `git add` makes the pointer. New bytes wait
in the Git data of the folder until `take` brings them to the store, or go to the server of
another computer at once.

The server also answers the batch interface of standard Git LFS, so `git lfs` keeps
its bytes in the same store. Its pointers keep their own form. In a folder that
`forge::lfs_agent::prepare` set up, its client gets every version from the store
without a server, through `forge::lfs_agent::answer` in the program of the host.

## Move a job to another computer

`transport::pack` stores a job's code, chosen files and session state as large
files and returns a `Packed` whose `parcel` is plain data
([types](../contract/README.md#place-jobs-on-several-computers)). `carry`
copies the objects to the store of the next computer. It can be repeated
after an interruption, and objects already there are not sent again. `unpack`
builds the folder beside its destination and renames it into place, so a
damaged or interrupted parcel leaves nothing at the destination.

- The code travels as a Git bundle with the branch, its commits and the
  uncommitted changes. The new folder has the same HEAD, the same staged
  changes and the same modified files.
- Only the current branch travels. Stashes and other branches stay behind, and
  `Slot::finish_sent` keeps the old folder if it still has any that were not pushed.
- Ignored files travel only when `Contents::files` names them. A named file that Git
  tracks travels once, with the code.
- Git LFS content travels too, named or not, and counts towards the limits: of the
  current files, the staged ones, the last commit and every commit that no remote
  has. What the checkout never fetched does not travel.
- Remotes, Git settings and the contents of submodules do not travel, so set the
  remote again.
- Every object is checked against its SHA-256 and size. Absolute paths, `..`
  and links that lead out of the folder are refused, as is a parcel over its
  `ParcelLimits`.

## What forgetting leaves behind

A withdrawal removes the text in one transaction from the seat's records and
memories, the registered product tables, the registered copies and the schedules,
deliveries, approvals and waiting messages that were tied to the source. Recall
erases its documents and index entries on its next synchronization, and Icarus
removes the text from its conversations. A query, a logical dump or a new
backup made after that no longer contains it. A restore of an older backup
applies the withdrawal ledger before it opens.

PostgreSQL also writes every change to its write-ahead log (WAL) first. After
the withdrawal commits, and after a restore, storage runs `CHECKPOINT` once.
This needs a superuser or a member of `pg_checkpoint`. If the server refuses,
the withdrawal is still complete and the server's own checkpoint follows later.
The checkpoint lets PostgreSQL remove or recycle older WAL files. It does not
erase them, so the bytes can remain in these places:

- the current WAL file, and recycled files until PostgreSQL overwrites them
- WAL that `wal_keep_size`, a replication slot, a standby or a WAL archive keeps
- old row versions and index entries until `VACUUM` and later writes reuse the
  space, and page images of them that later changes write to the WAL
- physical base backups, volume snapshots and free disk blocks
- backup sets made earlier, until their rotation removes them

Psyche never forces a WAL switch and never deletes WAL files, because a crash,
a standby or a point-in-time recovery can still need them. To bound the time,
limit WAL and backup retention on the server and encrypt the disk.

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
   A damaged or stale ledger blocks recovery. The next use repairs the one event
   that a crash or a full disk interrupted. It drops a line that was cut short and
   keeps a whole one. A logged withdrawal survives a
   lost database acknowledgement.
2. Register the host’s other tables with `Plan::new` in foreign key order. Supply
   schema-qualified lowercase names and roles for conversations, permissions,
   unfinished work and schedules. Conversation, derived data (including vector
   columns) and file rows identify their source with `seat bigint, source text`.
   Link copies through the seat's `made_from` edges. File rows also carry
   `bucket text` (files or brain), `sha256 text` (lowercase) and `size bigint`.
   Use Original for independent records such as world events. Register only
   canonical tables. Rebuild disposable recall projections from the restored
   records. Never reuse a projection from the previous database.
   A backup ignores the [three views](#one-ledger-and-three-views), and clearing a copy drops them.
   It ignores [`psyche_fleet`](../fleet-pg/README.md) too. The hub starts empty after a restore, and its
   computers join again. If `psyche_backend` holds schedules, deliveries or approvals,
   the backup holds them too. The restore marks their stores, and the
   [first opening](../seat-pg/README.md#schedules-deliveries-and-approvals) makes sure
   that nothing goes out for a second time. If `psyche_capture` holds a row, the backup
   holds its tables and every file that an original there names. The messages in
   `psyche_ingest` and their files are in it too, once there is an account.
   In these schemas, in `psyche_files` and in `psyche_session` a backup knows every table by name and the newest version.
   A table or version that a later program added stops the backup with its name, instead of being left out.
   Add a new table to its store in `stores!` of `src/schema.rs`, with its migration. Installation and recovery
   read that one declaration, and a unit test compares it with the files in `migrations/`.
   Install the complete plan with `plan.protect_copies(&mut db).await?`
   after product migration and again after restoring a fresh target, before
   admitting writers. It checks existing copies and installs triggers to
   reject late inserts and delete dependent rows with their source. Grant the
   writer access to check the sources and delete from every registered copy
   table. A failed deletion aborts the withdrawal.
3. `capture` reads one repeatable snapshot and holds the large-file collection
   guard while streaming referenced local or S3 objects. The manifest also
   seals each owned sequence's position and whether it has been called.
   PostgreSQL sequence reservations can advance during capture, so restored
   numbers may skip ahead. `verify` checks the
   manifest against the separate ledger and reads every part. Prepare a fresh
   database with `PostgresSeat::prepare` and the matching product migrations.
   Attach the core's `Sessions` adapter with `Plan::with_sessions` when
   the database has a journal binding. The adapter holds writers out of
   the snapshot and scrubs withdrawn sources before publication. Only
   one copy of a journal can be active. Retry an interrupted restore with
   the same set, database and folder. The sealed directory and PostgreSQL
   receipt distinguish a rollback from a lost commit response. Keep the
   target offline until the final search rebuild succeeds.
4. Route notifications and sends through `Ledger::dispatch` with stable action
   IDs. The ledger never goes back with a restore, so what went out stays out and
   the rest goes on without another question. `Plan::review` shows which permissions
   and dates a restore changed. Nothing waits for its confirmation.
   The ledger keeps one entry for each attempt, by its number and with a format
   version: `planned`, `dispatching`, `uncertain`, `delivered` or `failed`. A
   second attempt never replaces the first one. Version 2 records a permanent
   refusal as `never` or a retry time in milliseconds since the Unix epoch.
   The ledger blocks a permanent refusal. The sender checks the retry time.
   Version 1 failures remain readable and set no retry time. Older readers
   stop sending when they encounter a version 2 entry.
   An attempt without a recorded end
   is not a delivery, and neither is a `start` line of an earlier version. Look for
   it and `Ledger::record` the answer before another attempt. Entries in an
   unknown format stop every send with `Error::Format` and nothing else. Where the
   act cannot run under the lock, `Ledger::begin` and `Ledger::record` enclose it.
5. For an upgrade, pass the change to `Plan::upgrade`. It rehearses a new
   backup in a freshly migrated database and runs the change under the source
   locks only after the restored contents match. Keep the rehearsal database
   separate from the source.

For managed sets, create the ledger with `Ledger::create_tracked` and reopen
it with `Ledger::open_tracked(ledger_dir, &state_dir.join("checkpoint"))`.
Use that handle for the Forge, seat withdrawal callback and `Backups::open`.
Each acknowledged event advances the separate checkpoint under the ledger
lock. A mismatch blocks access. Keep all three files on reliable storage.
Never replace a missing checkpoint with one read from a backup.
If a program ends while it creates the ledger, call `create_tracked` again.

`Backups::run` handles a single scheduled or forced capture. Give it exclusive
use of a private backup root. Only sealed timestamped sets count toward
retention. Unknown files inside a set block pruning. Inspect hidden staging
and retired directories after an interruption before removing them offline.
Use `Backups::restore` with the same ordered table roles and an empty target.
Managed restore and upgrade rehearsal install the copy protections in the
import transaction after checking the surviving rows.
`Backups::upgrade` publishes the rehearsed set before invoking the installer
with the name of the set. `Backups::clear` empties a copy of the live database
for the rehearsal. `Databases` copies, removes and swaps whole databases on one
server. Close the live one before a swap. The swap changes both names in one
transaction or neither. `Ledger::last_change` tells whether restored data has
missed an event.

`links::Neo4j` uses the Query API of a dedicated graph database. The caller
supplies the authenticated scope and HTTP client. A PostgreSQL fallback tells
the core to schedule a rebuild. After an unconfirmed commit, read back first.

For databases using migration 0415, register the original dependency
tables in foreign-key order. The owner-only `links::dependencies::Scope`
checks the authenticated agent and holder's typed reverse walk against
PostgreSQL. A mismatch quarantines that scope until a full rebuild passes.
Restore rotates the epoch and audits the new generation in the import
transaction. The disposable `psyche_links` tables stay outside backups.

## The Git server

`forge` keeps the repositories of an installation with their issues, pull requests and checks. It uses the
installed `git` program, PostgreSQL and a private folder. No account, other host or network is needed.
Psyche Core puts it behind [`psyche git`, an agent's tool and the jobs of a fleet](../../apps/psyche-core/README.md#repositories-on-this-computer).
Another core opens it with its own database:

```rust,ignore
let service = Service::open(Forge::open(folder, ledger), database).await?;
let answer = service.ask(&Caller::owner("jo"), Ask::Repositories {}).await?;
let app = router(service, None); // Git over smart HTTP, files and the same questions
```

| Repository | For | Its main branch moves by |
| --- | --- | --- |
| `code` | A program. Create as many as you need | A checked merge, or the owner |
| `desk` | Files that people and agents work on together | Any member |
| `runs` | What runs leave behind | Any member |
| `inbox` | What was handed over and has no place yet | Any member |
| `research` | Long documents | Any member |

**A caller** is the owner, a member or a worker. A worker sees one repository and moves one branch of it. A
pass is the word a caller shows over the network. Only its digest is stored, and no backup holds it.
A core can admit its own words with `Admit`, as the hub does with the pass of a job.

**A branch only moves forward.** A push that would replace a commit is refused. A file is
written or deleted with the version that was read, as `expected` or `If-Match`. A later version in between is
a conflict, and nothing changes. `restore` brings back what one commit deleted.

**A merge** names one exact commit. That commit has to have passed `pushed` (the branch is at it), `changes`
(it changes something) and `merges` (no conflict with the branch it goes into now), each check that
`require` names, and every other check that reported. Nobody may have asked for changes. Nobody has to approve it,
unless `require` names `approval` for that repository. The owner gives it, or a member who neither opened the pull
request nor pushed a commit of it, and only the owner takes that rule back. A commit that comes later has none of this. `changed_tests` lists
tests that were removed, skipped or given other expectations, with what the text of the pull request says about each, so that a
reviewer sees them. It blocks nothing.
Asking again for a merge that went through returns that merge, so a lost answer is safe to repeat.

**A research document gets a number for each version.** `versions(after)` lists them, and `Service::hear` rings
when there are new ones (`NOTIFY psyche_forge_versions`). `Version::source()` names one exact version, such as
`git:research/tides.md/7@COMMIT`, and `Version::document()` the document whatever its version. A memory keeps both in
`made_from`. `version_of` and the question `source` lead from there back to the exact text and commit. Nothing is ever
written back from memory. [Atropos](../cognition/README.md#long-documents-in-versions) does the learning.

**One instant for everything.** A repository is a folder that never changes its branches. Each change builds a
successor that shares the unchanged files, and one row in PostgreSQL names the folder that counts. So
a backup sees issues, branches and files of the same moment, and a program that stops halfway leaves the old state.
A replaced folder stays for a day, because a backup or clone may still read it. `sweep` then removes it.

**Backups.** Construct the forge with the same ledger as the recovery plan and add `with_forge(&forge)`. Each backup then
holds every branch and tag, and a restore brings each commit back under its own ID.

**History is never rewritten**, also when the source of a file is withdrawn
([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)). Every older version stays at its address.
To remove a file, delete it: `delete` takes that one file off the branch, and `restore` can bring it back.
`checkout` and `write_from` are for a core that writes quotations itself. `write_from` refuses a source that is gone.

Keep the folder, the ledger and the archives out of reach of agents.
[`with_large_files`](#large-files-in-git) keeps large files out of the history. To sync with GitHub or another host, use the separate
[`psys-git-sync`](../git-sync/README.md).

## Verification

- `cargo test --locked -p psys-storage`
- `python3 scripts/ci/check_release_migrations.py`
- `python3 scripts/ci/check_migration_numbers.py --base origin/main`
- `python3 scripts/ci/check_migration_data.py --base origin/main`
- `python3 scripts/ci/check_domain_boundaries.py`
- `python3 scripts/ci/check_projections.py`

For live recovery tests use a disposable PostgreSQL with pgvector and database
creation rights. Set `PSYCHE_RECOVERY_TEST_URL` to its connection string and run
`cargo nextest run --locked -p psys-storage --features postgres-tests`.
The same command runs the lifecycle tests, which also need
`PSYCHE_POSTGRES_PROGRAMS` set to an unpacked server archive.
For link tests also set `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE` and
`PSYCHE_TEST_NEO4J_QUERY_URL` for an isolated writable Neo4j Query API v2
endpoint, then use `--features neo4j-tests`.
