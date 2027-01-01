<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psyche-mind

Keep a conversation in a local ledger, find memories with their sources,
and optionally ask a model to answer from those memories. Each space has
one owner. Anyone with access to the files can read the conversations.
Use separate storage directories for people who should not share access.

## Before you send text

`ingest` sends conversation text and relevant memories to the configured
model endpoint to extract claims in one pass per batch. The model cites
line numbers. The CLI links each claim to its full source line locally.
Later steps can also send earlier claims and supporting lines. `answer`
sends the question, reference time and selected memory text. It can first
send two conflicting claims with their supporting lines, once per pair.
Choose an endpoint you trust with that data.

Both commands read `ICARUS_BASE_URL` and `ICARUS_API_KEY` from the process
environment. Use the API root, with or without a trailing `/v1`. Supply
the key through your environment or secret manager. The CLI does not take
keys as arguments, write them to the ledger or print them in reports.
Keep secrets out of conversation text, questions and space names.

`PSYCHE_MEMORY_MODEL` and `PSYCHE_ANSWER_MODEL` name the extraction and
answering models. There is no default. As in the app, `PSYCHE_FORMAT` is
`openai-responses` or `anthropic-messages`. When unset, a name containing
`astra` or `opus` selects the matching format and any other name is an error.
The endpoint must support the model and format.

`fetch` downloads and verifies model files. `search` embeds and reranks
locally and never sends a question to the generation endpoint. The optional
database connection described below can send text and vectors off the machine.

## Try a conversation

Build from the workspace root. Make sure the endpoint, key and model names
are already in the environment before running `ingest` or `answer`.

```sh
cargo build --release --locked -p psys-mind-cli
mind="${CARGO_TARGET_DIR:-target}/release/psyche-mind"
"$mind" fetch
"$mind" ingest --space travel <<'JSONL'
{"session":"move","id":"1","speaker":"Mira","at":"2025-01-10T09:00:00Z","text":"I moved to Oslo in January and live there now."}
JSONL
"$mind" search --space travel --question 'Where does Mira live?'
"$mind" answer --space travel --question 'Where does Mira live?'
"$mind" stats --space travel
"$mind" forget --space travel --id 1
```

Give `ingest` one JSON object per line, in conversation order. Use string
IDs unique within the space. The prefixes `record:` and `stretch:` are
reserved. Each row needs a session, ID, speaker, RFC 3339 timestamp and
text. Use `"speaker":null` for background information. A row's `space`
overrides `--space`. The CLI groups input in memory until EOF and prints
one JSON report per space as work finishes. Progress and errors go to
standard error. `stats` alone counts spaces.

The timestamp's UTC offset sets the speaker's local date for words like
“tomorrow”, even before 1970. Replay with the same offset. Older ledgers
that kept only the instant continue to use UTC for those lines.

Set the optional boolean `person` to `true` only when the host has
confirmed that the space owner spoke that line.

```json
{"session":"move","id":"2","speaker":"Mira","person":true,"at":"2025-01-10T09:01:00Z","text":"Please always use metric units."}
```

All marked lines in a space must have the same nonempty speaker label.
The CLI keeps this label separate from the permanent owner ID. It uses
the label in claims and to select readings about the owner for the
opening. A null speaker cannot be marked.

Omitting `person` means `false`, including for lines in older ledgers.
An unmarked line never gets the `person` role, even with the same name.
It can still produce searchable claims.
Replaying a stored ID with a changed marker fails. Existing claims are
not relabeled.

## Storage and recovery

The default storage directory is `$HOME/.psyche/mind`. Setting `PSYCHE_HOME`
selects `$PSYCHE_HOME/mind`. Each space has a locked SQLite ledger with
its owner identity, original text, timestamps, claims, verdicts, progress,
withdrawals and cached vectors. Use local storage. SQLite uses a write-ahead
log with full synchronization. Use the SQLite backup API to back up an open
ledger. Copies and backups can retain withdrawn data.

After an interruption, repeat the input or run `ingest --space travel`
with empty stdin. Matching IDs are skipped, conflicting reuse fails and
withdrawn IDs stay withdrawn. A completed step has a receipt. An interrupted
model request may run again. A nonzero exit can leave committed work in
other spaces. Check `pending.extraction` and `pending.thought` for failed
steps. `coverage` lists omissions and rejected claims. Older receipts
remain readable. Incomplete reviews from earlier versions are never
scheduled again.
Ledgers created before step receipts can be searched but require a fresh
space and replay of the remaining sources to resume ingestion.

`forget` withdraws a source and records that depend on it. An unknown ID
withdraws nothing and remains available for new input. A claim with
independent supporting evidence can remain. Withdrawal does not recall
text already sent to an endpoint or guarantee physical erasure.

## Models and indexing

`PSYCHE_EMBED_MODEL` defaults to `exp-models/dragonkue-KoEn-E5-Tiny`.
Set `PSYCHE_JUDGE_MODEL=default` for the optional reranker or leave it
unset for rank fusion alone. Choose models before `fetch`. Model files
live under `models` in the storage directory unless `PSYCHE_MIND_CACHE`
overrides it. Use one embedding model per space. A space of the
earlier default, `sentence-transformers/all-MiniLM-L6-v2`, moves to the new one by
itself and embeds its lines again. With a PostgreSQL index, set
`PSYCHE_EMBED_MODEL` to the earlier model or use a separate space.

By default, ingest builds an in-memory index. Without a model directory
it can still extract claims using words and links. `--no-think`
stops after extraction. Local ingest in this mode skips the
encoder. `vectors` reports whether the encoder was enabled.

Search needs a provisioned encoder. It rebuilds the in-memory index for
each process. The first search embeds uncached lines and claims in batches
of up to 64 and saves them in SQLite by model and row ID. Later searches
reuse those vectors and embed each new question once.

Set `PSYCHE_MIND_DATABASE_URL` consistently to use PostgreSQL with pgvector.
Use a trusted local connection or private tunnel. The client does not
negotiate TLS. Initial setup requires permission to create the extension
and schema. The database holds searchable text, relationships and vectors.
Keep the local ledger and use one embedding model per database. Ingest and
withdrawal commit locally first. Repeat the command after a database error
to catch up. Search also catches up before recall.

The CLI checks the projection's embedding model and vector dimension
before checking its position. If they differ or the stored vectors have
no known model, rebuild the projection from the ledger with the matching
encoder before writing vectors. A live conversation can still use text
matches when a projection needs rebuilding. CLI search reports the
incompatibility instead of returning a partial ranking.

## Repeated and conflicting claims

Storing a conversation asks the model only to extract claims and derive
readings and pages. Code links a claim to an earlier one when their
vectors reach a cosine similarity of 0.95 and their names, numbers, dates,
negation and kind agree. Without an encoder only identical text is linked.
Both claims and their sources stay, so withdrawing one leaves the other.

If a search shows two claims that look like different states of one thing,
`contested` holds their record numbers. The memory text keeps both dates.
`search` stops there. `answer` asks `PSYCHE_MEMORY_MODEL` to compare that
pair, waits at most 20 seconds, stores the verdict and searches again.
`compare_calls` reports the request. Without that model, or a usable reply
in time, the answer uses both claims as found. A compared pair is not sent
again. Pass `--compare` to `ingest` to compare new claims while storing.
This can take many more requests.

## Reading the output

Rank decides which memories fit. The text then shows them from oldest to
newest, each with its date. A long original can be shortened to its opening
and the sentences closest to the question. `[…]` marks what is missing and
the entry has `"shortened":true`. `delivered` lists only the ranges shown.
Up to five conversations with the best matches also show the two turns
before and after each match. A withdrawn turn is never among them.

`search` returns `text` exactly as used by `answer`. It joins `opening`
and `heard` with a newline if both exist. `source_ids` traces the selected
text and `delivered` identifies verbatim source ranges. `items` includes
ranked candidates that may not fit. Check `paths` and `judge` for late
or failed work. A late path loses its votes. A late judge leaves the fused
order in place.

The CLI and live conversation use the same engine opening, ranking,
evidence checks and rendering. The CLI starts a fresh session, fits whole
opening entries into a quarter of `--tokens` and uses the remaining tokens
for recall. The default is 8192 tokens with `o200k_base`. Lower `--tokens` for a
model with a small context. It reports
heard ranges separately. Live sessions retain visible ranges across turns
and encode ranges in the note. The CLI uses the instant in `--now` or
the current time without supplying a local calendar offset to recall.
The ranked results use that instant, including before 1970.

`--recall-ms` sets a positive deadline per recall pass, defaulting to
1500 ms. Fitting the token budget can take multiple passes. Loading,
projection and question embedding are timed separately. Live recall
shares its deadline with embedding and index updates.

`embed_late` counts encoder calls taking at least 500 ms, one third of the
live question budget. The CLI keeps successful late vectors. `embed_failed`
counts errors and malformed batches. A slow failure counts in both. Search
counts only the question. If it fails, search still tries the other paths
and answer stops before sending. Ingest counts storage batches, retries
and neighborhood queries per space. `missing_vectors` counts lines and
claims still missing vectors at the final index update. With no encoder
all live lines and claims in the local view lack vectors.

`--jobs` limits concurrent model requests across spaces (1–256, default 8).
For a shared limit across processes set `PSYCHE_SLOT_ROOT` to the same
directory and `PSYCHE_SLOT_LIMIT` to the same number (1–64) per model.
The default is 8. `calls` summarizes
attempts, retries, failures and token usage. `calls.by_stage` separates
the stages. Unknown provider token counts can be null. Times ending in
`_us` are microseconds and those ending in `_ms` are milliseconds.

Run `cargo test --locked -p psys-mind-cli --features test-embed` for
offline tests, including restart, withdrawal, embedding failures and the
text sent to a local test endpoint.
