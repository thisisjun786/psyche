<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Live conversations

Construct `Parts::new(model, gate, sessions)` with a shared model, a
`psys_permission::Gate` and a function that opens the store for one
`SessionKey`. Use a separate file per key. Set `parts.plugs` and `parts.seat`
before `Icarus::new(parts)`. Every send checks the sources of notes against
the seat. A missing seat stops a sourced request before it reaches the model.

For each attempt the runtime passes the last distinct request's receipt
to `Model::wire_after`. A reset clears that breakpoint. The gateway checks
the recorded fingerprint before adding a Messages cache mark. Adapters
with movable marks should forward `wire_after` when wrapping a model.
Miss reporting compares the current request with the last recorded attempt,
including after reopening. A length recovery compares its summary request
with the accepted front it extends. Only a session with no receipt starts at `first`.

Set `parts.hands` to the tool adapter, and supply a trusted `parts.classify`
function. The default treats tools as outward actions. Include each available
tool in both the opening's definitions and its grant. A plug can narrow
permission. The gate decides again after a person answers.

Declare personal deliveries with `Rules::in_persons_name`. The worker must
return the exact approved payload from `Pending::final_call` and release only
that payload. A changed draft needs a new proposal and confirmation.
Use `Tools::prerequisites` for dependencies from the host's plan. Each
listed earlier act in this run must have a durable successful result.
Return an empty list for independent work. Return `None` for an unclear
link to hold outward work while reads can proceed.

To enable delegation, include `psys_runtime::delegate_tool()` in the
parent's catalog and `delegate` in its grant. The runtime classifies this
call as `Kind::Child`. The gate must allow it. A request supplies `name`
and `task`, with optional `tools` and a relative `folder` under the
canonical parent directory. The child cannot delegate or ask a person.
By default the child has no deadline and no turn limit, like its parent. Where
a product sets limits, only the parent's remaining turns are available, and a
deadline runs from the child's recorded start, including time spent offline.
On a [host's clock](#the-hosts-own-clock) each reopening starts it over.

Put only shared instructions in the caller's `Opening::fixed`. The child
gets that prefix and the approved task. Session text, instruction plugs
and notes from opening, hearing words, finishing actions or shortening
stay with the parent. A legacy child with inherited context stops after
worker reconciliation. Both sessions' action restrictions still apply.

Calls that copy private notes or session instructions are blocked before
asking for approval or delegating. This checks direct text copies, including
decoded argument strings and excerpts spanning the session instruction
boundary. Fragments shorter than eight characters must match a whole
argument value or call ID, so common status words can occur in other text
and field names. The granted folder and Markdown headings in instructions
are never private on their own. The check cannot recognize arbitrary
paraphrases. Permitted questions retain the exact proposed call.

Icarus calls the synchronous store factory on a blocking thread. It must open
or create a separate journal for each supplied same-owner key.
Set `parts.child_hands` to a factory that binds a fresh
tool adapter to the child key and confines it to the granted directory.
The host must verify directory identity on reopen and enforce confinement
on every access. Without this factory a child can only use the model.
Set `parts.child_tools` to exclude tools from inherited grants and reject
delegations that request them explicitly. The default allows all otherwise
eligible tools. Reopening can restrict the recorded grant further. It
cannot expand it.

By default, work that goes in circles adds a note to the next request that
suggests another approach. That is a tool failing three times with much the
same arguments and the same problem while nothing changed in between, or two
or three steps that ran three times over with the same results. An edit, any
other outward success, new words from the person or an added note restarts the
count, so editing and testing in turns is no repetition. Commands that
`sleep`, refused permissions and unknown outcomes do not count. The note never
causes a request, ends a run or blocks a call. Set `parts.guards` to `None` to
turn this off.

Set `parts.guards` to a `WorkGuards` for unattended work. It names the tools
that change files and the tools that can run the result. With `verify`, an
answer that follows an edit without a later successful run continues the same
run once, with a note asking for a check. A shell `command` counts as an edit
when it plainly writes files. It is no check when it only reads them, as `ls`,
`cat` or `git status` do. Any command the runtime does not recognise counts as
a check. Another such note requires a successful run first. The runtime skips
it when fewer than four turns remain or the grant lacks a running tool. Set
`verify` only when those tools need no further approval. Both notes are
recorded and appended, so earlier request bytes stay the same.

Set `parts.unfinished` to list the work that is still open. A finished answer
then continues the run with a reminder of up to five items, at most twice per
run. The second time needs a successful call since the first. The answer
stands at once when it asks or waits for the person, after a refused call,
after three rounds of nothing but failures and when fewer than four turns
remain. New words, a pending approval and a stop always come first. No call is
blocked. While work is open, the journal records why the run rests in a line
such as `rest question`. The other reasons are `waiting`, `approval`,
`refusal`, `interrupted`, `repeated-failure`, `no-progress`, `limit` and
`failed`. Without `parts.unfinished` nothing changes. Give sources only with
`parts.seat`, which checks them for withdrawal. Set `hold` only on work of the
message being answered. Other items never hold an answer, but a shortened
conversation still keeps them. Psyche Core supplies the
[work list](../kit/src/work_list.rs) that the model writes.

The parent syncs the child key before launch. Several children can run
together. Each records its end before the parent delivers the result once.
Reopening uses the recorded key. An inaccessible child yields `Unknown`.
Stopping the parent waits for its children and discards late answers.

When the person speaks with `Immediate` while children are at work, the next
request lists those children after the words. The list is a model-only note
with the name and call ID of each child in the order they were called. It is
appended, so the earlier part of the request stays the same for the prompt
cache. No child at work means no note.

Set `parts.child_model` to resolve the `model` and `effort` hints of a
`WorkerSpec` once the delegation is approved. Return a reason to keep the
parent's settings. The parent then reads that reason beside the result. To run a
child on another connection, name it in `WorkerModel::connection` and open it in
`parts.child_connection`. The parent's journal records the choice with the child,
so restarts and continued children stay on it. If that connection is gone, a
finished child is not continued and an open one fails. Its history never moves to
another provider. An outage there ends the child and not the parent. `Live::stop_child` stops one child and returns
`Status::Late` if it has already ended. `WorkerReceipt::read` collects the
result, usage and executed tools of one child from its journal.

Set `parts.child_carry` to give each child a value of your own, such as the
number of an order. The runtime asks for it once the delegation is approved,
records it with the child and returns it in `ChildIn::carry`, also after a
restart. Neither the runtime nor the model reads it. A delegation is blocked
if its value contains hidden text, since it could not be returned whole.

```rust,ignore
let first = Some((text, Delivery::Boundary));
let live = runtime.open(key, opening, How::Either, first).await?;
let mut events = live.events();
while let Some(event) = events.recv().await {
    match event.kind {
        EventKind::Question { id, .. } => {
            live.answer(id, Decision::No).await?;
        }
        EventKind::Ended { answer, .. } => {
            println!("{}", answer.unwrap_or_default());
            break;
        }
        EventKind::Failure(reason) => eprintln!("{reason}"),
        _ => {}
    }
}
live.close().await?;
```

`How::Create` requires an empty journal. `How::Resume` requires an existing
opening. Resume with either the caller's original fixed text and tail or
the complete recorded pair, including plug text. Both parts must match
the same form exactly. Older journals without caller boundaries accept
only the complete pair. Supply any recorded model change. The runtime
reuses the frozen instructions without calling instruction outlets again.
By default, `Parts::auto_resume` is true. New words on an unfinished run
arrive as `Boundary` before recovery. The writer reconciles recorded worker
identities before publishing events. An unknown outward result stays in
history. A repeat proposal with the same tool and arguments needs explicit
risk consent and then a separate approval of the new attempt.
The new question carries `Reason::RetryPermission` so a client can keep
the duplicate warning visible after a restart. Unattended callers should
decline both `Reason::Unknown` and `Reason::RetryPermission`, as well as any
permission whose `proposed` sequence is at or below `live.opened_at()`.

To compare a delivery ledger with the journal before continuing, set
`parts.auto_resume = false` before `Icarus::new(parts)`. Open with
`How::Resume` or `How::Either` and `first = None`. New and idle sessions
still accept a first message normally. For an unfinished run, opening
validates and replays history, repairs a doubtful tail and applies withdrawals.
It holds the writer but starts no model request, tool retry or child.
Inspect `events_after(0)` for history and `events()` for pending questions.
An existing external command may still be running.

- Opening an unfinished run with words, calling `say` or answering a question
  while deferred returns `Error::Busy`. No message or decision is accepted.
- `live.resume().await?` reconciles workers and resumes normal recovery,
  including approval checks. While a worker needs repair, it returns
  `Error::Busy`. Retry after the successful probe. One caller gets `Status::Taken`.
  With no deferred run, including after stop, it returns `Status::Late`.
- `live.stop().await?` checks outstanding launches and stops children without
  retrying work. An unknown external result stays unknown. Wait for
  `Stopped::Stopped` before using `say` for a fresh turn. A survivor report
  or an error leaves termination unconfirmed. A deferred stop retains the
  child key for repeated checks until its worker is confirmed gone.
- `close` or dropping the last handle releases the writer without recording
  a clean park or a terminal outcome for the deferred run. Await `close` for
  confirmation. The next opening uses its own `auto_resume` setting.

If a worker exhausts its retries while the final answer is being recorded,
resume without new words so the worker can confirm recovery. Until then,
the answer stays private and a new prompt returns `Error::Busy`. A successful
probe releases the saved answer once. Stopping discards it.

If a damaged final batch could have held a durable launch receipt, opening
records `Unknown` for each unresolved outward call in proposal order.
Calls still awaiting an answer keep their original questions. Reads may
run again. The outcomes and the journal's settlement marker share one
append, so another crash during opening cannot erase the uncertainty.
Only a later proposal to repeat the action asks for `Reason::Unknown`
consent. Store wrappers must forward the writer's doubtful tail number.

When a command outlives its worker, the session can reopen with an unknown
outcome for that launch. Words and reads still work. Each outward attempt
checks the original launch identity and reports the remaining executable
names and PIDs, or that exit could not be confirmed. A stop cannot report
success while that check still fails. Closing and reopening keeps the check
in force until the adapter confirms the command is gone.

During automatic recovery, if Psyche cannot confirm that a child's command ended, it
reports the outcome as unknown and warns that the command may still be running.
Psyche then stops watching that command and does not block new outward actions because of it.

Clone `Live` to send commands from several tasks. `say` returns a durable
message ID. `take_back` accepts queued words until reserved. `stop` waits
for termination or reports survivors. A `Stopped` plug hears of both. `close` parks the session and releases
the writer. A new `say` after `Ended` starts another run on the same handle.
Change settings, add notes or supply a summary while idle.

`events()` includes reminders for outstanding questions. If the run ends
before a successful answer acknowledges all arrivals, each `Unread` event
returns a message ID, delivery mode and `placed` flag. Only resubmit words
with `placed == false`. Placed words remain in history even if the model
never acknowledged them. Consume these events together
with `Ended` before advancing their shared cursor. `events_after(n)`
reads the durable history after cursor `n` without repeating reminders.
Consume `ToolOutput` and `ToolEnded` together before advancing their shared
cursor. Only journaled tool output is published. Text previews and
failure notifications have no durable cursor. Use `Ended.answer` for the
finished answer. Slow readers do not block the writer. The handle keeps
every event except text previews in memory for its lifetime, so `events_after`
can always replay. A preview is released once all current readers have passed
it. At most 1,024 unread previews are held, and a reader further behind loses
the oldest of them. With no reader, a run's end also releases the previews of
earlier runs. Child sessions publish no events of their own, but
each of their model calls reaches the parent's readers as `ChildUsed`, and each
tool that starts or returns as `ChildActivity` with the tool's name alone.
`Placed` says that the next model request carries a message that arrived during
the run.

Set `parts.context_window = Some(tokens)` before assembly to shorten long
conversations before sending. Without it, `parts.known_window` can name the size
of each model, including one selected later. The driver uses provider totals and estimates
new text at four bytes per token plus framing. It reserves 16,384 tokens, or
the requested output limit plus 4,096 if larger, up to half the window. A
window of 16,384 tokens or less reserves half.
If the prompt still leaves too little room, the driver halves the output limit
of that request until it fits with 4,096 tokens to spare. It keeps at least
4,096 tokens beyond a thinking budget. With less room it sends the original
limit and waits for a length refusal. The recorded limit never changes.
The [planner](src/compact/README.md) keeps up to 20,000 recent tokens or
half the remaining budget, plus protected exchanges. Open work and then the
notes of the `shortening` plugs stand word for word beside the summary, in at
most 16,000 characters or an eighth of the window's tokens. Half of that is for
open work, and items that do not fit are counted. Without a known window, a cut
after a length refusal allows 4,000. Each cut asks again and replaces the
earlier notes. Withdrawn notes, repeated ones and ones that do not fit whole
are left out. A cut can fall between
whole call batches during a single task.

With neither, the driver waits for a length refusal. Recovery summarizes the last
accepted input and retries with later exchanges intact. With no safe earlier
input the run reports failure. Only a length refusal of the summary itself
selects a local extract. Summary calls use the same model and tools but never
execute calls or stream text to the user. The writer records their usage
and the cut together. Stop cancels generation. A crash before sync can repeat
the summary request. After sync the journal supplies the handoff, its reason
and the surviving tail. A withdrawn
source invalidates a summary that used it. The host rebuilds from surviving
history before the next send.

Give trusted callers a `SessionSeat` through `parts.seat`. Engines read
through `RecordReader` and the driver commits what they propose. Call `live.forget(source).await` with the reference
returned by `Past` or the seat. The writer withdraws the ID at the seat
before recording the revision in the journal. If completion is uncertain,
reopen with the same seat and repeat the call with the original reference.
Opening reconciles the seat before returning. Repeating a completed
withdrawal adds no marker. Success includes [erasure of journal copies](../record/README.md#erasing-withdrawn-text)
within the opened writer's scope. If another affected journal is busy,
release its writer before retrying. A partial failure can leave the seat
withdrawal in effect while some journals still need erasure.

Before each send and action the writer asks the seat for withdrawals. Once the writer has a filter for withdrawn text, it holds reply previews
until it can check the full reply, including quotes split across deltas.

If another process holds the seat, `WaitingForStorage` tells the caller
after a quarter of a second. `live.stop()` ends this wait at once. The next
request finishes any erasure that the stop left out. A stop never interrupts
`live.forget`. While a session opens, `parts.opening_waits` names the wait
and `parts.opening_stop` ends it. The opening still succeeds, so call
`live.stop()` on it to record the stop.

Opening validates plug names. Two equal names prevent creation or resume.

Text is published as the model wrote it. Sessions with a seat or active memory or world
publish text only after the final answer is durable. Tool requests and
failed attempts supply no preview in those sessions. In standalone sessions
without these dependencies, subscribers see text as the reply arrives. After a
successful reply, only the remaining suffix of the checked answer is
shown. A reply that came without deltas is shown whole, also beside tool calls. If the final text differs, the recorded answer is authoritative.
Failed or interrupted attempts can already have shown part of their text. Summaries never emit text previews.

A call whose arguments are not valid JSON keeps its ID and records
`psys_session_journal::MASKED_ARGUMENTS` in their place. A host can store the same
reserved value to withhold a call it must not keep. The writer returns a
refusal that names the category and how to retry, before permission checks and
also after a resume. Other calls keep their own decisions.

Refusals never stop the turn, however often they repeat. The model gets the
reason each time and a corrected call runs. The turn budget is the only limit.
A failed append stops the writer.

When a model failure schedules a retry, the same batch records the delay.
Recovery waits the remaining interval without resetting the retry count.

## The host's own clock

A simulation, a replay or a product that controls time builds its plugs with
`Dispatcher::with_clock(plugs, clock)`. Plugs then see that date, and every
session and child is recorded at it, with the offset from UTC that the clock gives.
A later lookup of "yesterday" uses the same days. `Dispatcher::new` keeps the system clock.

Model calls, retries and child deadlines still wait in real time, and a `Receipt`
keeps the real times of its call. A host's clock cannot tell how long the program was
away, so a reopened conversation waits a recorded retry in full. Plug deadlines
are the exception: they follow `Clock::until`, which should normally sleep for real.

A host that opens a `Session` itself calls `Dispatcher::on_clock(session)`, or
`Session::with_clock` without a dispatcher.

`tests/live.rs` and `tests/live_tools.rs` contain runnable examples using
scripted models, a gated tool adapter and real files.

## External workers

An editor can request a patch and a batch host can request a report.
Call [external::install](src/external/mod.rs) with mutable `Parts`, one
outward tool name, the trusted supervisor, a fixed worker executable, a private
state directory, a protocol and a bounded queue for progress updates. It installs
the child tool factory and restricts child grants to that tool. Keep both
executables and state outside writable project trees. The core validates
the exact call and decides what to do with the returned files. The worker
cannot edit the project. Pass only approved task
material. Never pass account settings as task text.

Use `psyche-supervisor` from this crate or call `external::supervisor_entry`
at the start of the host executable before creating threads. Pass its absolute
path to the installer. The transport requires x86-64 Linux, Landlock ABI 3
or newer and seccomp filters. It fails closed without confinement. The
supervisor waits for journal release before starting the worker in an empty directory
with only standard streams, no inherited environment and no network access.
The sandbox permits the worker, the system loader and a fixed set of shared
libraries. Use a self-contained native executable. Script interpreters are excluded.

The tool takes `{"task":"review","outputs":["report.txt"]}`. Use unique
file names without directories. The JSON Lines request adds a fresh `id`.
Send zero or more `{"id":"…","percent":17}` lines and one final
`{"id":"…","artifacts":[{"path":"report.txt","text":"reviewed"}]}` line.
The JSON-RPC variant wraps the input in `session/prompt` with a top-level
`id`, progress in `session/update` with `id` in `params`, and artifacts
in `result` with the original top-level `id`. This is a single-request
interface for protocol adapters. Product cores own full ACP negotiation.
Requests fit in 4096 bytes and the whole response must be under 256 KiB.
Slow consumers can miss progress. The durable result is independent of it.

Icarus accepts only a clean exit and a matching receipt after reaping
descendants. It compares each nonempty text file byte for byte and returns
the verified contents in the journal result. Cancellation closes the control
pipe. Missing termination evidence keeps the stop unconfirmed. A missing
or invalid receipt leaves effects unknown and prevents automatic retry.
The parent receives verified receipts in journal order, even if the next
model request is refused, its response is truncated or the child runs out of turns.
If the gateway becomes unavailable, the whole run stops. After repair the
parent receives the saved receipt without launching the worker again.
A model answer cannot replace them. Re-delegating the same task after uncertainty requires a risk decision,
even with a new child name.

Some programs need the network, the project and the sign-ins of the user, such as another
coding agent. `external::install_open` runs one without the sandbox, with fixed arguments and the
host's environment except Psyche's own settings. Its answer can have any length. The rest holds
unchanged: a durable release before it starts, checked files, and a stop that is confirmed only when every process
it started is gone, also one that left its session. [Psyche Core calls T3 Code](../../apps/psyche-core/T3-WORKER.md) this way.

Keep the per-launch proof alongside its journal for recovery. The host owns
retention of the private `<state>/<launch-id>/work` directory. It can inspect
partial files after a crash. Remove staged files only after durable settlement
and reconciliation of any uncertain effects.

## Programs

Include `psys_runtime::code_tool()` in the opening's catalog and `run_code` in
its grant, and set `Parts::scripts`. The [kit](../kit/README.md#programs) does
both. A model can then call its other tools from a JavaScript program.

The program runs in a child session where it takes the place of the model. Each
batch it proposes is recorded as an answer with calls, so the gate, the journal,
a stop and the parallel rules treat those calls like any others. The results
stay in that journal. The parent gets what the program printed and returned.

- A program has the tools of the session that wrote it, except `delegate` and
  `run_code`. A worker cannot run programs. A call that needs the person's
  answer is refused.
- `Parts::program_tools` and `program_hands` add tools for programs alone. A
  delegated child never gets them. The gate judges them with
  `Rules::may_program`.
- It can make any number of calls. Only its own computing time is limited.
  Like any run it ends when its last 50 steps all failed.
- If the outcome of a change is unknown, the result names that call even when the
  program hides it, and the call to `run_code` counts as unknown.
- A tool behind `call_tool` counts under its own name. `Parts::classify_call` can
  say which of its calls only read.
- What a program puts in `store` stays in memory while the session is open, never
  in a file. Each value remembers the messages and notes the conversation held when
  it was made, and those of the values it was made from. Withdrawing any of them
  removes it, and so does a summary that replaces the call.
- A program that fails, also because the process restarted, does not run again.
  Its result lists the changes already made and the failed calls that may have
  changed something first.
