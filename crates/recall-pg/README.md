<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# PostgreSQL recall view

The tables belong to [Mnemosyne](../storage/README.md). Migration numbers below
are those in [the recall folder](../storage/migrations/recall).

Pass a pool from [`psys_storage::pg::pool`](../storage/src/pg.rs) and the embedding dimension to
`PgView::new(pool, dims).await`. Each owner has one embedding model.
The first connection needs permission to create the `psyche_atropos` schema
and the `vector` extension in `public` if absent. An existing installation
can be in another schema. The connection needs usage on that schema.
Owners in one database can use different models and dimensions. An owner's
first binding or vector settles both. `bind_embedding` then answers
`RebuildRequired` for any other, and a write of another dimension fails.
To change an owner's model, call `replace_model`, which drops the vectors and keeps
every text, or `clear` the owner and replay its journal.
Searches compare every vector of the owner without an index, so the limits of
pgvector's indexes do not apply and up to 16,000 dimensions work.
Record numbers and withdrawals belong to one seat journal. If a database
holds several, name the journal with `with_journal(id)`. Each keeps its own rows.
The pool and database must be trusted. The host authenticates the owner.

An upsert locks the owner's mark through commit. Equal marks succeed
without changes. If either counter regresses, `apply` rolls back and
returns `Unsure` with `mind::ports::STALE_MARK`. Read both counters again
and rebuild the delta. Gaps are valid. Sequence and
mark values must fit signed 64-bit integers. `record:<seq>` at revision 1
is reserved for records. Supply a complete delta to `apply`. When only lines
or missing embeddings arrive, use `supplement(owner, expected, lines, vectors)`.
It takes the same lock and returns `false` on a stale mark. Resync in that
case. A successful supplement leaves the mark unchanged and never replaces
text or an embedding. A failed client can read the
mark and replay. Clearing removes that owner's projection, including tombstones.

Migration 011 checks existing and incoming documents. Search accepts original
lines and the six claim kinds. Hypotheses and methods stay in the commit seat.
Withdrawn documents retain only an empty body after scrubbing. Separate
journal markers retain a numeric revision to prevent stale replays.

Migration 013 renames the schema from `psyche_recall` to `psyche_atropos` and
keeps every row. If an older program has since built `psyche_recall` again, the
next opening drops it.

Migration 014 gives each owner its own embedding dimension. Existing rows keep theirs.

Migration 015 adds the shadow index. Existing rows keep everything and count as its gaps.

Migration 016 cuts Korean particles from names and search words, by the rules of
`mind::korean::stem` in [`psys-cognition`](../cognition/README.md). It gives existing
Korean rows new search keys and keeps their text and vectors.

Migration 018 keeps one extreme row from stopping the view. A text is found by its
first 128 KiB and a name by its first 128 letters, because PostgreSQL refuses a larger
index entry. Existing rows keep their text, vectors and search words. A NUL, which
PostgreSQL cannot store, becomes a space.

A search that its caller drops is cancelled, and its connection leaves the pool.

Migration 012 keeps peer entries outside search. The pool role should be a
non-superuser without `BYPASSRLS`. Forced row security uses the authenticated
owner and its agent as transaction-local settings. `peer_entries` reads the
traits and tastes of the person in sequence order. Rows about feelings, the
relationship or the agent itself can remain from earlier versions and are never
returned. The engine must recheck the seat and session access
before delivery. Under the mark lock, a loss of the entry, a claim, a
deduction or an original removes the whole entry and blocks delayed writes.
An exact retirement leaves other revisions eligible.

For a dump rehearsal, run the ignored `private_patterns_recheck` test in
the `view` suite with two disposable databases on one PostgreSQL 18 server.
Point `DATABASE_URL` at the source and set `RECALL_RESTORE_TEST_DATABASE`
to the name of the empty destination. Use matching `PGHOST`, `PGPORT` and
`PGUSER` for the client utilities. The test restores the old projection
after the seat withdraws a witness and checks the first engine read.

Each search uses a single statement snapshot. `known_by` checks both claims
and the time of the verdict. `replaced` includes past versions, with the
effective end clipped by any known Changed or Ended boundary. `Kept` retains
the original span. The metadata returned by `claims`, `versions` and
`verdicts` describes the current state. Recheck withdrawals at the commit
seat before showing evidence to a model.

The engine supplies deltas from `Commit::read` and `fallen_since`. `PgView`
never queries the commit seat. For a complete rebuild, stop view
clients, drop only `psyche_atropos`, reopen the pool and replay the journal
and seat. Leave the shared extension installed.

## Durable memories in the seat database

`memory::MemoryBook` stores Atropos's originals in `psyche_seat.memories`, not
in the disposable projection. Bind it to one authenticated seat, owner and
project, and pass the live withdrawal authority, also for a restored database.

- `resume` stores the pending buffer, removes due rows from the working set and
  writes the next record in one transaction. Clear the buffer only on success.
  It returns the items left out because their source was withdrawn or replaced.
  An error that names an item means that it conflicts with the seat, the scope
  or its stored copy, or that its text cannot be stored. Fix or remove it.
- `settle` does the same for a long absence in short transactions, and also stores
  the reported uses before it archives. A failure leaves a stored prefix and
  archives nothing. Continue after `through`. For the uses, `events` returns the
  event IDs that memories remember. `next` in the result says when to call again.
- A row is due from its `prune_at` on, unless a confirmed use or handoff is younger
  than the time from `created_at` to `prune_at`.
- `demote` removes one exact record from the working set. It stays readable
  under the same scope.
- `record` applies one event confirmed by the host: an exposure, a use, a
  handoff or a decision event. Give each event a stable ID and retry an
  uncertain result with it. A record remembers its last 64
  IDs, and separately those of its last 64 exposures. It ignores an unknown event
  that is no newer than one it has forgotten, so report a backlog oldest first.
- `report` applies many events, and the latest ranking of each memory. `habits`
  returns the counts and archive flags without any text.
- `read`, `find` and `search` include archived rows. Pass rows with `Stored::due` to
  Lachesis. `Stored::doctor` is a warning and must not fail a health check.

Each write asks the withdrawal authority before it locks the seat, so the
authority may use the same database and pool.

Installation recovery rebuilds the `memory_words` full-text index from
the surviving memory payloads before publishing the database. The same
search works on a new installation without that index. The separate
`PgView` projection needs a fresh view and the engine's startup
`follow` pass with the restored journal, seat and configured embedder.

Every statement filters by scope. For enforcement by PostgreSQL too, connect as
a role without `BYPASSRLS` that does not own the table. Grant it `USAGE` on the
schema, `SELECT, UPDATE` on `seats`, `SELECT` on `sources` and `SELECT, INSERT,
UPDATE` on `memories`. Withdrawal and recovery use the table owner.

## Claim visibility and editions

The host sets optional `confidence` and `revision_state` on each claim.
An untagged record cannot establish approval. Use `Scope.edition` to request
`Latest` or `Approved` at the inclusive knowledge cutoff. A replacement
chain orders tagged editions even when their effective dates are missing
or retroactive. An intervening private edit stays hidden when tracing
the next visible approval. A subsequent approval,
explicit correction or ending of the approved record retires it. Recall
quotes only the selected edition and its own evidence. Ordinary recall
keeps the history.

`Visibility::Private` and readings are for the authenticated agent matching
the holder. Shared entity searches and factual walks exclude both, even
as seeds or intermediates. Required descendants inherit restrictions.
`differences` compares readings across holders and excludes private
ancestors. For a source cited by both visible and hidden claims, only
the visible quote ranges can be retrieved as evidence. Blank spaces
preserve the original UTF-8 byte offsets. Raw claim and verdict inspection is for the trusted host.

## Source lineage

`Said.of` carries the host's `Copy` or `Relay` reference. Migration 007
checks the optional field on new writes. Older documents have no such
field and read as `None`. A link records provenance only. Withdrawing
an original does not withdraw an independently stored copy.

`recall::roots(view, owner, seq).await` follows the claim's evidence and
derived bases, then batches source reads by depth. `sources` includes the
intermediate references. `roots` contains the distinct terminal references.
Both lists are sorted. Missing and withdrawn lines terminate at their
reference without returning words. A cycle uses its smallest reference.
`unknown` counts roots without confirmed originality. The current Outlet
cannot assert originality, so every terminal reference is unknown.

## Inspecting the view

Pass `Inspection { minimum, known_by, limit, fiction }` to each inspection.
Use `fiction: false` for real claims or `true` for invented claims. The
selection applies to every hop, comparison, seed and result. Supply
both cursors required by the caller. A lagging view returns `Unsure` even
when the answer would be empty. Each call reads one snapshot. Fetching
the required mark and checking for subsequent withdrawals at delivery
remain host responsibilities. `known_by` is inclusive and applies to
replacement decisions too. Migration 006 indexes exact relation identifiers
in existing documents without replay.

* `walk(owner, walk, at, steps, read)` returns `(entity, distance)` in
  entity order. `Walk::Near(start)` and `Walk::Path(start, end)` use
  current facts in both directions. A missing path gives an empty list.
  `Walk::Inside(place, predicate)` follows incoming facts as of `at`,
  excluding corrections and clipping changes and endings at their known
  boundaries. A positive-length cycle can reach the container itself.
* `preview(owner, source, read)` ignores `fiction` and follows citations of every revision of
  the original ID. `fall` lists all affected claim sequences, including
  derived claims. `redraw` lists the subset reachable from another
  surviving citation or unaffected parent. These are candidates for new
  records. The returned IDs do not authorize reuse of old text. Use
  `known_by: None` for confirmation. The whole dependency closure must fit
  the limit or the operation returns `Unsure`.
* `differences(owner, subject, read)` compares live readings across holders.
  `overlaps(owner, single, read)` compares overlapping live facts for the
  supplied single-valued predicates. Both leave explicit verdicts alone.
* `shared(owner, seeds, read)` counts distinct seed claims sharing an
  entity with each live claim, including itself. Both sides use the
  subject and object of a relation, falling back to `about` only when
  there is no relation. Names follow `by_links` normalization. Multiple
  matching names count once per seed. Ties use sequence order.
  The caller supplies claim IDs. `by_meaning` can also return lines when
  lines have embeddings. Normal recall fuses independent paths, including
  `by_links`, which excludes its seeds. It does not automatically expand
  the nearest claims through `shared`.

The seat supplies both fallen original IDs and fallen record IDs. A preview
models the loss of **every** citing record even if one citation remains.
For actual withdrawal, apply the complete seat delta. Sending only an
original ID can leave a multi-citation record in the projection.

On first open, migration 003 backfills the live tables from `docs` in the
initialization transaction. Allow space for a second copy of live embeddings.
Subsequent inserts, losses and restorations maintain these tables in the
same transaction as the mark. A withdrawal checks direct citations for
remaining evidence, then follows required parent links. A changed comparison
refreshes its endpoints using all surviving comparisons for each endpoint.

## The shadow index

`shadow_vectors` holds a second vector per document, of a model that runs on the
host's computer. It serves while the model of the main index gives no answer.
`by_shadow` searches it alone with a question vector of its own model, in every
scope of `by_meaning`. Scores of the two models are not comparable, so nothing
here merges them. The engine selects one index per question.

Each index tracks its own model and its own gaps. `bind_shadow` and `marks.shadow_model`
name the model. `missing_shadow` lists the standing documents without a shadow vector,
from the partial index `missing_shadows`, and `fill_shadow` adds them under the
owner's lock. A gap belongs to a document instead of a position, so a part that
failed in the middle is found again. Filling one index never touches the other.

The vectors have 384 numbers in a `halfvec`, about 78 MB for 100,000 documents
without keys and row headers. Where pgvector is older than 0.7, the column is a
`vector` and stays one. They are stored with length one, which fits the range of
`halfvec`. Search is exact, as in the main index.

`replace_model` gives the main index to another model. Its vectors move to the shadow
if they come from the given shadow model, and are dropped otherwise. `replace_shadow`
empties the shadow for another local model. Call either only while no other session
uses the owner's index.

Withdrawal and retirement set `docs.fallen`, and the trigger on that column deletes
the shadow vector in the same statement. A row that has fallen takes no new one.

## What withdrawal erases

Migration 005 scrubs previously fallen documents and removes their dependency
entries and verdicts. During `apply`, a withdrawal covers all revisions of
the original ID, including revisions that arrive later. The seat also reports
every record that cited the original, and the view drops each one even when
another original still supports it. Only when the seat has not reported the
record does a direct claim stay on its remaining original. A derived claim
falls with any required parent. In the same transaction as the mark, the view removes live projections
and clears the fallen documents' bodies, search terms, names, relation fields,
evidence, time fields, comparison state and vectors. Only owner, reference,
sequence, parent references and the fallen flag carry information. Empty
values satisfy the remaining non-null columns. The withdrawal log retains
identities to prevent replay from restoring the content.

While the view lags, raw `View` reads can still return old data. For delivery,
set `Query.seat`. Recall checks evidence before judging. Before returning, it
checks `Note.from` and every ranked hit against the seat. The engine checks again at publication.
An unavailable seat or a withdrawn reference blocks delivery. Recheck before
reusing a previously delivered note.

This is logical erasure for new snapshots. Old snapshots may still see older
row versions. Old heap and index pages, WAL segments, replicas and backups
can retain text after commit. Ordinary `VACUUM` makes space reusable and
`CHECKPOINT` flushes pages. Neither guarantees overwriting the bytes. WAL
and backup retention policies must account for this separately
([limits](../storage/README.md#what-forgetting-leaves-behind)).

On a disposable cluster, a byte search after `VACUUM` and `CHECKPOINT` found
a withdrawn word in the word index after migration and a withdrawn line in
the document heap after crash recovery. Both were absent from current rows.
To reproduce the file check, run `tests/residue.sql` through `psql` with
`-v removed='...' -v control='...'` and file-read privileges. Use a small
isolated database with one segment per relation. It reads main forks using
`pg_relation_filepath`, including indexes and TOAST. Require `complete` on
every row and a positive control offset. A zero removed offset only means
that exact byte sequence was absent from that file. Compressed data, WAL
and backups are outside this check.

## Search

The default scope reads live vectors and intervals. Migration 004
backfills learning times on live vectors. For meaning with only a cutoff,
search the live vectors learned by then and the indexed documents replaced
strictly later. These sets are disjoint. Each contributes at most its first
k rows under the same distance and tie order as the final merge. Version
history and time restrictions use the general document path. Withdrawals
still apply at every cutoff.

* **Meaning** uses exact cosine distance over visible rows, with stable ties.
  Empty and zero vectors leave the other paths usable. The live heap holds
  the owner, reference, optional sequence, learning time and float32 vector. Sixteen hash
  partitions accept new owners without DDL. Owners can share a partition,
  so the query retains the owner predicate. Parallel scans request six workers
  subject to server limits. No HNSW index is needed.
* **Words** uses PostgreSQL `simple` lexemes and GIN. Each distinct matched
  term contributes `1 / sqrt(visible document frequency)`. Divide by the
  sum of weights of query terms present in the snapshot. If enough documents
  match every term, they all score one and the partial search can be skipped.
* **Links** takes the strongest match. Shared active evidence or a parent
  link scores 3. A direct name scores 2, a name across one relation scores 1.
  Divide each name score by the square root of its visible claim count.
  Seed claims are excluded. Resolve standing `same_as` and `document_link`
  edges before taking the relation step. A document uses its full path
  or an unambiguous filename. A `not_same_as` conflict blocks the component.
* **Time** scores `1 / (1 + gap in milliseconds)` using half-open intervals.
  Undated claims use the utterance time, then the learning time. A GiST
  overlap search and two ordered B-tree searches supply the nearest k
  overlapping, earlier and later intervals respectively.

## Reproduce

Use separate disposable databases for the view tests, isolation test,
timing run and crash test. The peer isolation test creates a temporary role
inside a transaction and requires role creation privileges. Set `RECALL_ISOLATION_URL` for isolation and
`DATABASE_URL` for the other runs. Examples use a local connection without
TLS. Run from the workspace root.

```sh
cargo test --locked -p psys-recall-pg --test view -- --ignored
# Start with an empty database, including no preinstalled vector extension.
cargo test --locked -p psys-recall-pg --test isolation -- --ignored
# A separate fresh database selected by RECALL_UPGRADE_URL
cargo test --locked -p psys-recall-pg --test upgrade -- --ignored

cargo build --locked -p psys-recall-pg --release --examples
bin="${CARGO_TARGET_DIR:-target}/release/examples"
"$bin/timing" load 0 100000
"$bin/timing" load 100000 100000
psql "$DATABASE_URL" -c 'ANALYZE'
"$bin/timing" measure > exact.json
"$bin/timing" known-by exact.json
# After a verified crash and restart of the full disposable database
"$bin/timing" after-recovery
for size in 1 10 100; do "$bin/timing" withdraw "$size"; done

export CRASH_BIN="$bin/crash"
for chunk in {1..10}; do
  bash crates/recall-pg/tests/crash.sh "$chunk" || break
done
```

The timing run uses synthetic clustered 384-dimensional embeddings, eight
owners, 100 distinct probes on the 60% owner and top 10 per path. Each
probe starts all four calls together. Run the driver on the database node
to include local client round trips. The initial 200,000 pairs contain no
withdrawals or verdicts. The largest owner has 120,000 claims and 120,000
original lines with embeddings. The cutoff run repeats meaning alone and
compares the ordered results. `after-recovery` reads marks, times one
withdrawal without prefetching the documents and checks the result.
`withdraw` measures 100 single withdrawals and 20 commits per larger size,
checking the affected lines, claims, a surviving pair and the mark outside
each timer.

For inspection timing, use a separate empty database. Run `timing
load-relations`, `ANALYZE`, then `timing inspect`. This loads 200,000
embedded claims and their unembedded original lines for one owner.
There are 120,000 tree edges, 40,000 competing assignments and 40,000
readings. Each path has 100 samples. Near uses three steps, path five
and containment ten. The output limit is 100 except for the two lists of
20 in meaning and shared-entity lookup. The combined timer includes both
round trips and seed selection, without rank fusion.

To exercise both sources of names, use `timing load-mixed` instead of
`timing load-relations` in an empty database. The outer 40,000 leaves
retain their `about` names without a relation. Run `ANALYZE` and
`timing inspect` as above.

On a separate full load, `timing deep` measures one withdrawn line supporting
125, 250, 500 or 1,000 claims. Two chains descend from a single direct quote.
The driver rotates the sizes over 20 rounds and checks the mark, line,
descendants and a surviving control outside the timed commit.

The PostgreSQL candidate's scan-only sweep crossed 150 ms p95 between
1 million and 1.5 million live vectors for one owner. Recheck earlier on
the target host. Count both claims and lines, other owners in the same
partition and concurrent demand for parallel workers.

### Earlier measurements

The release driver ran inside the PostgreSQL 18.7 and pgvector 1.0.0
container. Each run used 400,000 rows and the largest owner for every
probe. Times are nearest-rank p95 milliseconds on a shared node.

| CPUs | Workers per gather | Container / shared buffers | Meaning | Words | Links | Time | All four together |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 4 | 2 | 1 GiB / 256 MiB | 108.16 | 94.36 | 37.26 | 4.06 | 108.16 |
| 8 | 6 | 1 GiB / 256 MiB | 96.82 | 86.83 | 67.12 | 3.98 | 104.24 |
| 8 | 6 | 16 GiB / 4 GiB | 40.81 | 51.33 | 17.61 | 2.49 | 51.35 |

The four-CPU profile used `work_mem=16MB`, `maintenance_work_mem=128MB`
and `max_parallel_workers_per_gather=2`. On eight CPUs the smaller
configuration ran first, with a restart before increasing memory.
The inclusive `known_by` probe took 720.82 ms on four CPUs and 688.21 ms
on eight CPUs with 4 GiB shared buffers for meaning alone. Every run
returned the same ordered top ten for all 100 queries.

On four CPUs, `EXPLAIN (ANALYZE, BUFFERS, WAL)` of `propagate.sql`
after a restart showed primary-key lookups on dependencies and documents.
One line and its claim changed. Execution took 6.79 ms including 3.73 ms
in two `sync_doc` calls. This probe was rolled back before timing commits.

For each profile below, each of 100 verified server SIGKILLs was
followed by recovery, opening the view, reading the marks and timing the
first single withdrawal through commit. Restart and verification time
are outside the timer. The maximum first commit was 25.01 ms on four CPUs
and 17.09 ms on eight. The remaining rows measure consecutive commits
without intervening restarts. Times are p50 / p95 in milliseconds.

| Lines withdrawn per commit | Samples | 4 CPUs, 1 GiB | 8 CPUs, 16 GiB |
| --- | ---: | ---: | ---: |
| 1 immediately after recovery | 100 | 19.89 / 21.51 | 11.14 / 13.30 |
| 1 | 100 | 5.88 / 7.25 | 5.83 / 6.65 |
| 10 | 20 | 12.72 / 14.78 | 13.12 / 14.22 |
| 100 | 20 | 46.87 / 119.90 | 46.25 / 113.97 |

Each line here supports one claim. The 2,400 withdrawals removed exactly
4,800 live vectors. Larger dependency trees can cost more.

### Crash test

The crash test **kills and restarts a container**. Set `CRASH_HOST` to the
SSH host and `CRASH_CONTAINER` to a dedicated `moirai-view-crash-*` container
you created. Forward its PostgreSQL port to the local client, or set
`CRASH_HOST=local` and use a fixed loopback port on the Docker host. The driver
checks the cluster identifier. A test trigger pauses the second transaction
at the mark update. Each cycle kills both processes at that point, requires
Docker to report only `kill 9` and `die 137` among kill, stop, OOM and die events, checks
all physical rows and the visible view before retrying, then replays twice.
