# psyche-record

Give each session a dedicated file. `FileStore::open` opens the handle and
`Session::open` takes an exclusive, nonblocking OS lock through `Store::open`.
Keep the same file in place while it is open. The lock lasts until drop.
Only trusted host code should select the store, policy and session identity.

Each physical line is a v1 JSON object with `v`, `session`, the first
logical sequence number `seq` (starting at 1), and `lines`, an array of
JSON texts preserved byte for byte. A newline completes the whole batch.
The final `sha256` member checks the original object before the member was
added. Opening syncs a damaged or unterminated final batch to a new
`.torn.N` file before truncating and reporting `torn`. Damage before the
last batch stops recovery. A newer version is left untouched.
`append` checks the current writer and sequence, then syncs before success.
This file adapter does synchronous file I/O when polled. After `Unsure`,
reopen and read the journal before reconciling any uncertain action.

`Session::items` returns typed entries in journal order. The session key
and sequence identify an immutable line. Its revision starts at one.
`record_at` takes the time in Unix milliseconds and `record` uses the clock.
`Words` identifies the person's text and `Answer` holds the agent's blocks.
`Note` records the plug name and the note's sources. Match `ToolResult`
to its call in the preceding answer by ID to recover the tool and arguments.
Use `How` for the actual outcome and `Ended` for the time and reason a run
finished. `events::for_run` selects the inputs for `Run::restore`.

Record `Words` at arrival before acknowledging it. Only `Placed` puts
the message into the request. Record `Pending` to reserve an unanswered
question or child's result slot when the conversation continues. Recording
a later result fills any such earlier slots in the same durable batch.
`LateTool` and deferred `ChildSettled` append the outcome as a new message.
The original placeholder stays unchanged.

Opening rebuilds the validator once. Each subsequent append validates only
the new entries. Requesting a snapshot with `items()` copies the journal.

Use `record_batch` or `record_batch_at` for an opening with notes, placement
with notes or withdrawal with replacement. All entries share a timestamp and
one physical line. Resolve required hooks before creating a file. Optional
failures become `PlugFailed` entries with a masked, single-line reason.
`rebuild_progress(target)` selects a checkpoint whose inputs have survived
withdrawal. Both positions are inclusive. Checkpoints are private to recovery.
`proposed(run, id)` returns the sequence of the answer that first proposed
the act, across revisions. Use `QuestionWhy::Unknown` for uncertain outcomes.

`Running::stop` returns `Stopped { gone, text }`. Use `into_result()` for
the same `ActResult::Stopped` that `finish` can return on a limit. Pass
`result.into_entry(call_id)` to `record` for a full masked result. A survivor
has `How::Unknown` until the host can establish its fate.

Pass the full tool output to `record`. It masks the whole string before
clamping the requested byte range inward to UTF-8 boundaries. Use
`0..usize::MAX` for the whole string. Paging uses the full masked text.
Replay uses only the recorded range. Keep unmasked progress private.

`Session::read` returns the JSON payloads in order. `Session::note` masks
recognized secrets and exact values configured with `with_hidden`.
An `allowed` array records one batch with each act's run ID, id, revision,
kind, tool, exact arguments and SHA-256 digest. Restrict access to the file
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
use psyche_permission::{Decision, Gate};
use psyche_record::{Begun, FileStore, Session};
use psyche_types::{Call, RunId, SessionKey};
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
fn run(_: psyche_record::Begun) {}
fn bypass(call: psyche_types::Call) { run(call); }
```

```compile_fail,E0308
fn run(_: psyche_record::Begun) {}
fn bypass(token: psyche_permission::Allowed) { run(token); }
```

Only the journal issues `Begun`.

```compile_fail,E0451
use psyche_record::Begun;
fn forge(allowed: psyche_permission::Allowed) -> Begun { Begun { allowed } }
```

A permission can be spent once, and the journal supplies the record.

```compile_fail,E0382
use psyche_record::{Session, Store};
async fn reuse(s: &mut Session<impl Store>, token: psyche_permission::Allowed) {
    let _ = s.begin(vec![token]).await;
    let _ = s.begin(vec![token]).await;
}
```

```compile_fail,E0061
use psyche_record::{Session, Store};
async fn substitute(s: &mut Session<impl Store>, token: psyche_permission::Allowed) {
    let _ = s.begin(vec![token], "read a file").await;
}
```

Every session requires an identity.

```compile_fail,E0308
use psyche_record::{Session, Store};
async fn anonymous(gate: &psyche_permission::Gate, store: impl Store) {
    let _ = Session::open(None, psyche_types::RunId(1), gate, store).await;
}
```
