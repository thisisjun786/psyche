# psys-session-journal

This package was `psys-record` in `0.0.1-alpha.1`. That version stays on
crates.io, and later ones come under the new name. The journal files are unchanged.

Give each session a dedicated file. `FileStore::open` opens the handle and
`Session::open` takes an exclusive, nonblocking OS lock through `Store::open`.
Keep the same file in place while it is open. Only the writer may replace
it during erasure. The lock lasts until drop.
On Unix, opening a writer removes group and other access to an existing
journal. If the permission change fails, opening fails.
Only trusted host code should select the store, policy and session identity.

## Where journals are kept

`Sessions` reads and writes through the `Journals` port. `Sessions::at(folder)`
keeps each journal in a file. That is the light mode, which needs no database.
[`psys-session-journal-pg`](../session-journal-pg/README.md) keeps them in
PostgreSQL and is what Psyche Core uses for a folder that is bound to it. Both
pass the same tests. A writer of either is a `SessionStore`, which `create`,
`resume` and `fork` return. With both, attached files stay in the folder
unless there is a [library](#files-of-a-conversation) for them.
`backup_originals` and `restore_originals` carry those of a store that has no
journal files. `take_file_journals` hands the files of a folder to another store.

## Time of a line

Lines are recorded at the system time. `Session::with_clock(clock)` records later
ones at the date of a simulation or a replay instead, and `with_offset_lookup` sets
its offset from UTC. Only recorded times follow the clock. `record_at` and
`record_batch_at` take a single time.

## Session directory

`Sessions::at(folder)` works for a chat client or a batch review service.
Use `create(&key)` for a new file or `resume(&key)` for an existing one,
then pass that `SessionStore` to `Session::open` with the run and gate.
The host checks required opening hooks first. On Unix, new session roots
and owner directories are created with mode 0700 subject to the umask.
Existing directories retain their permissions. Choose a private root.
Each owner has a separate directory. Session names are hex-encoded UTF-8
and limited to 111 UTF-8 bytes for creation and forks. This reserves
room for `.jsonl.torn.` and a 20-digit number within 255 filename bytes.
Longer existing names still open when their journals are intact.

`set_title(&key, title)` replaces a title separately from the conversation.
`list(&owner)` includes damaged sessions. `history(&key)` returns original
words, visible notes, answers and full results. It excludes internal
reasoning, private notes, checkpoints and withdrawn notes. `receipts(&key)`
returns attempts unchanged, including missing counts and times.
When a host marks an answer pending, readers wait for a release receipt
before showing the answer or offering the exchange to memory. A fork
cannot copy a pending answer. After a stop, it copies only the stopped
outcome. The writer retains the private response for recovery.
Readers take no lock, read up to the initial file length and leave an
unterminated batch untouched. A damaged complete line fails the read.

`entries(&key)` is for trusted application code. It returns typed items in
journal order, inclusive fork boundaries with original session keys, and
launch receipts with sequence and time (absent on older launches). Merge
by sequence. Withdrawn text is cleared in place and `withdrawn` lists the
affected sequences. This includes unconfirmable copied lines when the
origin is missing, damaged or shorter than the copied sequence.
This view includes private items. Use `history` for
display and the writer's original journal for recovery.

For a trusted drill-down, call `entries(&key)?.summary_trace()` and use
`latest()` or `SummaryId::Recorded(seq)` with the sequence returned by
`record(Entry::Shortened(...))`. The same durable item contains the inclusive
cursor. No second write or index repair is needed after a restart.
`expand(id, offset, limit)` returns one page of child summaries or originals.
A later handoff links the preceding handoff and a short extract of the newly
covered messages. Follow each returned ID to read the originals in placement
order, including full results. An equal-cut rebuild starts from the
surviving originals. IDs are local to the session. Refresh the snapshot and
check sources again before use after a withdrawal.

`current(&key)` returns the same view from this journal and the ones it was
forked from, without reading the owner's other sessions. Use it to answer a tool
call in the session itself. `summary_trace().originals()` lists every surviving
original in placement order, without private notes and hidden reasoning.

A tool that repeats recorded lines returns `ActResult::Quoted` with their
sources. The result keeps them in `from`. A withdrawal of any of these lines, or
a change to one of them during erasure, replaces the whole result, because
a slice of a sentence matches no later comparison. `look_back` calls lose
their arguments with it, and `Past` leaves their results out.

A withdrawal in another session or an unavailable original can invalidate
a copied handoff. Obtain a fresh `view` with `rebuild_view(&key)?`. Rebuild
from the originals in `view.entries` and call `record_rebuilt(&view, summary).await`.
The same append records which omissions the rebuild accounted for. A later
loss invalidates that handoff again. This does not revoke the original.

`fork(&key, seq, name).await` publishes a complete prefix under a new key.
Choose a settled point. The fork retains the original affinity and sequence
positions, omits private recovery state and carries later withdrawals forward.
The opening stores the inclusive end and original session name of each
copied segment. A nested fork clips this list at its own cut. Copied lines
keep their source IDs, and only the session that recorded the end offers
the completed run to `Past`.
The host checks for newly fallen sources before sending. Independent
conversation and approval decisions survive erasure.

## Files of a conversation

`Session::files()` keeps the files of a message or a tool result. `put` stores the original as
`files/<sha256>` beside the owner's journals and returns a `Hold`, which the
writer commits once the message is recorded. The journal keeps only the hash,
size, type and name of a file. `load` checks the hash and returns `None` for
a missing or changed original. `add` and `open` do the same in pieces, for files
too large to hold in memory.

With `Sessions::with_library` new originals go to the one store of the
installation instead. Those beside the journals stay readable. The journals still
decide which originals stay, and the owner's folder keeps the locks for that.

All sessions of an owner share one copy, so a fork needs none of its own. A
purge clears the files of a withdrawn message with its text in every journal
first. It then deletes each original that no journal names any more. After a
crash in between, the next open finishes the work. Nothing is deleted while
one of the owner's journals cannot be read, because it may name the file.

`Sessions::backup` carries every original that a message still names. A
restore leaves out the files of messages withdrawn since. A `FileStore` opened
on its own path has no place for files and refuses them.

## Deleting messages

`Sessions::clear(&key, &[seq])` empties the text and files of these messages and
results in this session and every fork, and returns the numbers that are gone.
The line, its number, its time and the outcome of each call stay, so the order,
a resumed session, a summary and a fork keep their shape. Results that
repeated the words as a quotation go too. Nothing else follows: no memory,
summary or later answer is looked for. It waits for a writer to finish and
refuses nobody afterwards.

A deleted line has a higher revision. `Past` leaves it out, and
`Past::gone(&owner, &refs)` tells in one lookup which sources were deleted since a
memory read them. Atropos asks that right before it quotes.

## Erasing withdrawn text

After the seat confirms a withdrawal, the host records the marker and calls
`Session::purge_withdrawals` on the same writer. A `Sessions` writer checks
its owner's journals, including existing forks. A standalone `FileStore`
has authority over its own file only. Affected files are validated, locked
and replaced individually with synced, checksummed batches. Sequence numbers,
offsets, approval decisions, launch receipts and unresolved outcomes stay in
place. A changed tool argument cannot authorize an action. An unavailable
writer, a damaged batch or a saved tail containing a copy stops completion.
Reopen and retry after resolving the obstruction. A crash can leave a
partially completed sweep. The seat and durable markers drive the retry.

The opening stores lengths and SHA-256 digests to recognize verbatim copies
in later replies and results across restarts. New tokens of at least 256 bytes
also store a rolling checksum to skip nonmatching windows. A digest must
confirm the first match. Further occurrences are compared directly with
that match during the scan. Treat these tokens as private because short
values can be guessed. Matching respects word boundaries and does not
identify arbitrary paraphrases. The original and linked notes lose their
text, and affected summaries must be rebuilt from surviving messages.

`Past` reads ended runs in end-time order, even if no engine was attached.
It includes a person's words only once placed. A cancelled follow-up
stays out of memory. Withdrawal affects replies from placement onward,
while the words keep their original arrival identity and time.
This trusted view includes the original notes given to the model. It pairs
actual results with recorded calls. A withdrawal changes the stretch revision
without changing the source of surviving words. What the agent wrote after
seeing the withdrawn text, and the results of tools it then called, are left
out too, in any session its notes reached. A handoff readmits later replies
only if none of these came before it. The person's own words stay. Ask again
for `ended` when `stretch` returns `None`.
An ended run is offered even while a tool result is pending. Later evidence
raises the same stretch's revision. Its end time and earlier line IDs stay
unchanged. Both history and `Past` include visible Responses refusals.
`Past` assigns results to the run that proposed the call, even when
another run records them. `history` keeps the flat journal order.
Each `past::Line` carries the offset recorded with its original item,
including after a fork or shortening. `Entries::utc_offsets` uses the
raw sequence minus one as its index, so gaps do not shift later values.

`Past` and `history` collect withdrawals from the owner's readable journals.
`Past` skips damaged files individually. Check `list` for those files.
These, `entries`, `delivered_notes` and the lists of exchanges keep the structure
of each journal in memory without its words, and read a file again once its
length, times or identity change, or if it was written within the last two
seconds. Clones of one `Sessions` share this, so keep a handle rather than making
a new one for every read.
`Past` offers a copied line only while it can read the original session
through that line. In a nested fork, each segment has its own origin.
If an origin is missing or damaged, words added after that fork and
segments from other readable origins remain available.
A withdrawal stored only in an unreadable file is unavailable until recovery.
For example, the withdrawal may have been recorded only in a damaged fork.
A reader that needs certainty must ask the seat, which is told first.

Each physical line is a v1 JSON object with `v`, `session`, the first
logical sequence number `seq` (starting at 1), and `lines`, an array of
JSON texts preserved byte for byte. A newline completes the whole batch.
Each logical item line can carry `utc_offset_min` beside `item`. The
writer records the host's minutes ahead of UTC at the item's instant,
including daylight saving, and omits the key if lookup fails. A present
value must be an integer in `-1440..=1440` or the line is damaged.
Missing values, including those in older journals, read as `None`.
Readers never consult the current time zone to fill them in. Use zero
for date calculations when unknown. The item codec and model bytes
are unchanged.

A line of accepted words also carries the host's
[`Arrival`](../outlets/src/store.rs). Set it with `Session::with_arrival` and
read it with `Session::arrival`. `world_required` says whether the run needs
its world. A missing key means the journal predates it, and then only the
`requires Cradle` note names the dependency. `world_exchange` is present and
true when a resident took part. Both must be booleans or the line is damaged.
A fork copies them with the words. It also keeps the `requires <engine>` notes of a run it
cuts before the end, so the copy cannot go on without those engines either.

A running process may keep using the previous time zone after the system
time zone changes. Restart the process to pick up the new zone. Daylight
saving transitions within the same zone need no restart.

The final `sha256` member checks the original object before the member was
added. Opening syncs a damaged or unterminated final batch to a new
`.torn.N` file before truncating and reporting `torn`. Damage before the
last batch stops recovery. A newer version is left untouched.
Keep the numbered copies with the journal. A damaged line ending in a
newline, or a batch whose checksum matches with zero or one trailing
byte removed, may have been confirmed. `Session::doubtful_tail()` keeps
reporting its number across opens. `torn()` describes only this opening.
A short, incomplete write alone creates no doubt. Store wrappers forward
the underlying number with `Writer::with_doubtful_tail`.

While doubt remains, `begin` refuses outward actions. Pass the last
answer's outstanding outward results as `How::Unknown` in proposal order
to `settle_doubtful_tail(events).await`, skipping open permission questions.
Pass an empty vector if none qualify. The marker, outcomes and any earlier
pending slots are synced together. Reads may resume. Ask about an unknown
action only if it is proposed again.

`FileStore::open` creates or opens the file handle synchronously. The async
`Store::open` and `Store::append` methods use a small, lazily started pool of
standard threads for locking, scanning, repair, writing and syncing. Other
tasks can run while the disk is busy, even on a single-threaded executor.
`append` checks the current writer and sequence and waits for the whole batch
to sync before reporting success. A submitted write may finish after the
caller stops waiting.

Before opening the journal or appending, and again after syncing, the writer
checks that its path still exists. On Unix it also checks the device and inode
against the open handle. If the file has disappeared, moved away or been
replaced (Unix), saving stops with `StoreError::Unsure` and a reason to show
the user. The writer neither recreates the file nor writes to a replacement.
After `Unsure`, locate the original journal, reopen it and read it before
reconciling any uncertain action.

`Session::items` returns typed entries in journal order. The session key
and sequence identify a stable position. Its revision starts at one.
Automatic masking is off
([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)). Words,
notes, answers, call arguments and tool results are kept exactly as given.
`Sessions::with_hidden` remains for existing products and changes nothing.
The journal can hold a secret that a person or tool put in the
conversation, so protect the file.
`record_at` takes the time in Unix milliseconds and `record` uses the clock.
`Words` identifies the person's text and `Answer` holds the agent's blocks.
`Note` records the Plug name and the note's sources. Match `ToolResult`
to its call in the preceding answer by ID to recover the tool and arguments.
Use `How` for the actual outcome and `Ended` for the time and reason a run
finished. `events::for_run` selects the inputs for `Run::restore`.

Record `Words` at arrival before acknowledging it. Only `Placed` puts
the message into the request. Record `Pending` to reserve an unanswered
question or child's result slot when the conversation continues. Recording
a later result fills any such earlier slots in the same durable batch.
`LateTool` and deferred `ChildSettled` append the outcome as a new message.
The original placeholder stays unchanged.

`ChildStarted` requires an outstanding call in the same run. A subsequent
call can reuse a settled ID with a different child. Legacy starts without
a live call keep their raw sequence but are absent from `items()`.
Only the run that started a child can record `ChildSettled`. Settle every
child before `Ended`, including when the run keeps dying. Use `Unknown`
when recovery cannot establish an outcome. On reopen, a premature end
from an older writer keeps its raw sequence but is omitted from `items()`.
If an older writer settled a child from a recovery run, `items()` attributes
the settlement to the originating run and `read()` keeps the recorded bytes.
Resume the original run to record the missing settlements and a valid end.

Opening rebuilds the validator once. Each subsequent append validates only
the new entries. Requesting a snapshot with `items()` copies the journal.

Use `record_batch` or `record_batch_at` for an opening with notes, placement
with notes or withdrawal with replacement. All entries share a timestamp and
one physical line. Resolve required hooks before creating a file. Optional
failures become `PlugFailed` entries with their reason. Nonblank
diagnostics retain their original whitespace. Call arguments and opaque
provider items require complete JSON. Free text does not.
`rebuild_progress(target)` selects a checkpoint whose inputs have survived
withdrawal. Both positions are inclusive. Checkpoints are private to recovery.
`proposed(run, id)` returns the sequence of the answer that first proposed
the act, across revisions. Use `QuestionWhy::Unknown` for uncertain outcomes.

`Running::stop` returns `Stopped { gone, text }`. Use `into_result()` for
the same `ActResult::Stopped` that `finish` can return on a limit. Pass
`result.into_entry(call_id)` to `record` for a full result. A survivor
has `How::Unknown` until the host can establish its fate.

Pass the full tool output to `record`. It keeps the whole string and
clamps the requested byte range inward to UTF-8 boundaries. Use
`0..usize::MAX` for the whole string. Paging uses the full text.
Replay uses only the recorded range.

`Session::read` returns the JSON payloads in order. `Session::note` appends
a visible note.
An `allowed` array records one batch with each act's run ID, id, revision,
kind, tool, arguments and SHA-256 digest. Erasure can retire the arguments.
Restrict access to the file
because these arguments can contain sensitive data.

Choose a fresh `RunId` for each new run and reuse it on resume. A launch
receipt belongs to that same run. Within one opening, the journal rejects
repeated starts for a given run, act number and revision. Across openings,
only an identical unfinished read may begin again, once per opening. A read
has no outward effect. The host confirms the old worker is gone first.
Outward and child starts remain single-use across restarts. Old approval
records missing the run ID cannot safely be resumed.

The host passes each `Begun` by value to the tool runner.

```no_run
use psys_permission::{Decision, Gate};
use psys_session_journal::{Begun, FileStore, Session};
use psys_types::{Call, RunId, SessionKey};
fn run(action: Begun) { let _ = action.call(); }
async fn dispatch(key: SessionKey, id: RunId, gate: &Gate, store: FileStore, call: Call) {
    let mut s = Session::open(key, id, gate, store).await.unwrap();
    if let Decision::Allowed(token) = gate.decide(s.key(), id, call, None) {
        let mut batch = s.begin(vec![token]).await.unwrap();
        run(batch.remove(0));
    }
}
```

Neither a raw call nor a permission can enter the runner directly.

```compile_fail,E0308
fn run(_: psys_session_journal::Begun) {}
fn bypass(call: psys_types::Call) { run(call); }
```

```compile_fail,E0308
fn run(_: psys_session_journal::Begun) {}
fn bypass(token: psys_permission::Allowed) { run(token); }
```

Only the journal issues `Begun`.

```compile_fail,E0451
use psys_session_journal::Begun;
fn forge(allowed: psys_permission::Allowed) -> Begun { Begun { allowed } }
```

A permission can be spent once, and the journal supplies the record.

```compile_fail,E0382
use psys_session_journal::{Session, Store};
async fn reuse(s: &mut Session<impl Store>, token: psys_permission::Allowed) {
    let _ = s.begin(vec![token]).await;
    let _ = s.begin(vec![token]).await;
}
```

```compile_fail,E0061
use psys_session_journal::{Session, Store};
async fn substitute(s: &mut Session<impl Store>, token: psys_permission::Allowed) {
    let _ = s.begin(vec![token], "read a file").await;
}
```

Every session requires an identity.

```compile_fail,E0308
use psys_session_journal::{Session, Store};
async fn anonymous(gate: &psys_permission::Gate, store: impl Store) {
    let _ = Session::open(None, psys_types::RunId(1), gate, store).await;
}
```
