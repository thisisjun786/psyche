# Icarus runtime host and driver

Run `cargo test -p psys-runtime` to exercise scripted Plugs, private model
streams, replay, retries, two concurrent drivers and process death. No model
account is needed for these tests.

Run `cargo run --locked -p psys-runtime --example one_turn` for a
scripted conversation using the library without the command-line app.

See [Live conversations](LIVE.md) for the caller API and restart semantics.
With `FileStore`, the scripted auto-approved read measured 11 synced journal
appends from session creation through the final answer. Run
`cargo test -p psys-runtime --test live_tools auto_allowed_read -- --nocapture`
to repeat the measurement. The test counts successful appends and compares
them with physical lines. A logical loop write can require several appends.
Authorization and launch receipts must reach disk before releasing a worker.

## Performance and reliability gate

The [Icarus kit](../../tests/icarus-kit/tests/gate.rs) joins the runtime to a real
`Gateway` and runs an offline loopback server with Python 3. A single
file-backed session executes 104 tools and checks 208 requests, streamed
previews, final answers and recovery from a torn write. On Linux, peak RSS
above the fourth turn must stay within 32 MiB over the next 100 turns.
This ceiling includes retained history for this workload. It is not a
constant-space claim for arbitrary transcripts.

Run the [paired gate](tests/gate/run.py) from the workspace root on Linux
with a separately built copy of the
[legacy runtime from #294](https://github.com/thisisjun786/psyche/blob/f20d8625fff3bbd0b4aafc1063ed62bb7ec46d47/agent-runtime/README.md).
The comparison is separate from CI so Rust tests need no legacy installation.

```sh
python3 crates/runtime/tests/gate/run.py --pi /path/to/launcher
```

The launcher is an executable script that gets no arguments. It sets the state
folder variable named in that README to `$XDG_STATE_HOME` and replaces itself
with the runtime's headless JSON-line session (`exec`).

- Five pairs alternate run order. Both engines warm up on the same two
  turns before repeating a tool turn and a text turn. Each Icarus
  median must match or beat pi. One host times both line protocols, excluding
  startup. Icarus runs its live session API and synchronizes its file journal.
  Both hosts read the same sample file in separate fresh workspaces. Each
  run starts with empty home, state and temporary directories. The gateway
  checks the instructions, conversation history, high reasoning effort and
  single permitted read on every request. Legacy pi always advertises ten
  built-ins. The gate checks that exact catalog, rejects every request to
  use a built-in and offers only `lookup_sample` to the live provider.
  Each turn has 60 seconds. The local Messages limit of 20,384 tokens leaves
  room for pi's 16,384 high reasoning tokens and its required 4,000 token
  answer buffer.
- `turn_ns` covers submission through completion including both model requests.
  `tool_ns` spans the gateway's terminal tool request event through receipt
  of the resulting model request. `first_ns` measures submission to the
  first nonempty safe text on the separate text turn. `delivery_ns` starts
  at the gateway's first text delta and ends at that same visible text.
- Stop timing ends when the stalled model stream drops. All nine samples
  in the serial release gate must be at most 1 ms. Parallel workspace tests
  apply the same limit to the median to tolerate scheduler preemption.
  Any timer advance fails either run. A warmed Plug must reuse its thread
  for 128 sequential calls.
- A cold reopen validates the journal. Repeated launch recovery checks
  must parse only four new records after 32, 1,024 or 8,192 prior records.
  The test invalidates the consumed prefix and checks against a fresh scan.
- An extra execution, exposed value, recreated journal or leaked child
  state fails the gate. Missing named checks and incomplete responses fail too.

Add `--live` for twenty billable requests to Experiential using
`deepseek-flash-latest` with high reasoning and a shared 2,048-token output
limit per provider request. Install PyYAML and configure the Experiential
provider in `~/.omp/agent/models.yml`. Only the local gateway reads that
file and calls the fixed HTTPS endpoint. It checks the returned model ID and
compares provider fingerprints when supplied. A bare alias cannot establish
the underlying model revision. Each pair uses the same synthetic prompt.
Each engine must execute the model's single
validated tool call and return its result before the gateway streams the
continuation with a synthetic value. The gate checks the complete
answer and compares `tool_ns` and `delivery_ns`. Live `first_ns` and `turn_ns`
both cover the tool turn, including provider latency, and are reported
separately. Warmup turns always use local responses.

## Session integration

Build one `host::dispatch::Dispatcher` per assembly. Names are stable,
lowercase and unique throughout the assembly. Keep the dispatcher across
turns so blocked or panicking Plugs remain quarantined. Each call takes one
input and a `Cancel`. A slot keeps up to four idle threads for reuse. Concurrent
calls can start additional threads and each uses its caller's Tokio runtime.
`host::session::SessionOutlets` records failures before returning contributions.

Icarus, Mnemosyne and the selected gateway are required. An assembly requires
an engine by [declaring its plugs](../outlets/README.md#declare-what-a-run-cannot-do-without),
whatever their names. Set `Parts::world` for a scheduled world without a
resident. A failed lookup retries only its own slot after the declared waits,
50 and 100 ms by default. The journal retains the count across restarts.
Session creation resolves instructions before requesting notes. Required
lookups follow their declared order. Atropos declares itself last because
recall tracks a fact as delivered when it returns. Optional notes run
together after the required lookups.
The journal and the model still receive notes in registration order.
`Live::health` shares the first terminal cause with children and workers.
An unfinished run cannot resume with a required engine removed. Only an engine
declared `with_worker()`, or a scheduled world, can hold back a saved answer
until its worker reports. An engine that works only when asked never does.

`ActResult::Attached` returns files from a tool. The runtime saves them and the
result names them. One the model cannot take, or that would not fit, fails the call
with the reason. `Live::say_with` attaches files to a message. It refuses a file the current
model cannot read, or a message no request could hold, with `Error::Files`
before anything is stored or recorded. A file already in the conversation
never stops it: a model that cannot read one gets a line of text. Each send
reads the originals again and checks their hashes, so its bytes are the same
after a restart.

When a host supplies an optional graph index, wrap its primary recall Plug
in `host::graph::GraphRecall`. Matching notes always come from primary
storage. Graph checks and link repairs run separately, using a second
reader of the same journal. Neither a model nor a store changes on failure.

A synchronous Plug that blocks its own thread can outlive the deadline.
Its answers are discarded and that slot stays unavailable.

| Method | Input | Output | Missing answer | Deadline |
| --- | --- | --- | --- | --- |
| `instructing` | owner, session | fixed and session parts | refuse opening | 5 s |
| `opening` | owner, session | notes | stop for required plugs, otherwise omit | 3 s |
| `heard` | owner, session, words | notes | stop for required plugs, otherwise omit | 1.5 s |
| `act_before` | owner, session, tool, arguments, outward flag | strictest objection | deny | 2 s |
| `acts_after` | owner, session, settled acts | notes | omit | 1.5 s |
| `shortening` | owner, session | notes beside summary, within a shared limit | omit | 3 s |
| `child_ended` | owner, parent, child, outcome, product's own field | none | continue | 0.5 s |
| `stopped` | owner, session, whether the end is certain | none | continue | 0.5 s |
| `uncertain` | owner, session, call ID, tool, arguments | none | continue | 0.5 s |
| `ended` | owner, optional session, label | wake hint | continue | 0.5 s |

An error, panic, oversized response, deadline or cancellation discards the
whole contribution. An empty `act_before` returns `NoObjection`. The
permission gate still decides and the caller must journal authorization
before executing. Test each Plug with `psys_outlets::plug_test::broken`, as
`tests/matrix.rs` does. `host::dispatch::plug_test::check::<O>` runs one boxed
Plug through this dispatcher in a Tokio test. `tests/swap.rs` shows that
memory, feelings and a world can each be left out or exchanged alone.

Borrow the current `psys_session_journal::Session`, dispatcher and cancellation
flag in `SessionOutlets`. For creation resolve `session::opening_batch`
before creating a file and pass the result to `Session::record_batch`.
A required failure returns the list to the caller. On resume
compare settings in the session owner and reuse the recorded opening.
Record `Entry::Words` before acknowledging arrival. Call `place` by ID
after pending result slots have been filled. A repeated answer from one
heard Plug is omitted while that entire answer remains in the request.
Equality also includes note order, visibility and exact source revisions.
The dispatcher refuses two Plugs with the same name, so the journal can
attribute each note after a restart. Keep these names stable across restarts.
Use `before` with the exact
call before policy evaluation. Record each result in call order, including
`Pending` where a child or question is parked. Call `after` once when all
acts from the answer have settled. Supply `shorten` a complete `Shortened`
with its source revisions and anchors. Key each view by the result entry's
journal sequence and supply a byte range within its text. Runs can
reuse provider call IDs. Withdrawal preserves the recorded views.
Notify `ended`, `child_ended`, `stopped`
and `uncertain` after the outcome is durable. Reopen after an uncertain write.
Optional failures use `PlugFailed`. Each opening or placement and its notes
share one durable batch, as do withdrawal and replacement.

Call `host::history::prepare` before **every** send. Supply an async
compactor that accepts surviving originals and returns a completed summary.
Summary extraction checks adjacent text together before cutting excerpts.
Live and private calls send text and signed items unchanged.
The compactor owns chunk boundaries and progress. A failed rebuild leaves
the original record intact. A changed source set invalidates the result.
Two failed source checks stop the request. An absent seat is
valid when there are no sources to check. `visible` omits hidden and withdrawn
notes. For subsequent requests `prepare` replaces a withdrawn user message
in place with `[withdrawn by the user]` and rebuilds affected summaries.
The first receipt for the changed conversation records `Reset::Withdrawn`.
`Live::forget` also erases stored copies in replies, calls and results.
See [journal erasure](../record/README.md#erasing-withdrawn-text) for scope
and recovery after an interrupted operation.

The runtime never links a model crate. Hand it a `Model`, a `MeasuredModel` and a
`budget::Allowance` from [psys-outlets](../outlets/README.md).

The judgment runner takes any `JudgmentProvider`, waits as long as its
`time_limit_ms` allows and sends prompts unchanged. Each `JudgmentReceipt` names the
`Provenance` of its answers, and a stand-in for a dedicated judge needs
[more confidence](../model/README.md#judgments-without-a-dedicated-judge).
Pass originals that can be withdrawn through `judge_while`. The runner rechecks
them before every split send and before releasing answers.
`judge` requires one scope for the whole batch. `judge_independent` groups
mixed questions by owner, visibility, reference time, revision, model path and
deadline, then splits each group at the provider's cap.

Set `Parts::selector` to choose which offered notes follow each message, for
example with Lachesis's `Assembler`. The live loop places the words through
`SessionOutlets::place_with` and rebuilds a summary that cites a withdrawn
source first. It shortens history after placement, so a selector that finds the
history too long returns the notes that must stand rather than refusing.

Set `Parts::turn_observer` to inspect each recorded message with its recalled
notes before the writing call. The observer has 1.5 seconds and returns
nothing to the turn. Implement `JudgmentHost::is_standing` to recheck its sources
for withdrawal before each send. Bind its health with `Icarus::open_with_health` so a
required provider can stop the run. Register `Dispatcher::with_delivery_restore`
to advance a collector's delivered ranges only after the journal has them.

## Private work

Share one `host::private::PrivateHost` per runtime. Hold its `person()`
guard during interactive work. Use a stable lane for each kind of work.
`Host::private` uses the lane for both prefix and account, validates the
schema and retains only receipts and the final outcome. A declared read
requires a `Looks` handler. Use `Runs::one` with empty looks for normal work.

Give a `drive::Driver` an `Arc<dyn DriverSeat>`, `Runner::Private`, owner,
minimum hold in milliseconds and maximum attempts. Call `work` once per
wake. A claim permits up to twelve strictly smaller retries across all runs.
The hold covers all run limits plus the longest limit once. Each call gets
at most the time left since the wake after reserving later runs. When less
than one millisecond remains for a call, `TimedOut` leaves the counted
claim in place. After expiry a new wake can retry the step. Only the seat
can give up a timed-out step after `max_tries`. A request rejected as too
long still gives up immediately if no further shortening is possible.
Alternative hosts must enforce the supplied wall limit. A failed model
connection, cancellation or yield releases the claim. Unusable answers and
permanent refusals consume attempts. Wait until `Held` expires and recheck
`Unsure` by key. Use `done` to find the next step even after withdrawal.
`Halted` reports three keys for one engine and owner. Correct the underlying
problem before explicitly calling `DriverSeat::resume`.

Several workers of one person belong in one `host::line::Line`. Give each its own host with
`PrivateHost::in_line`, a `Rank` and a name, and pass the same line as `Parts::line`. A run of the
person then stops all of them, and they go on by rank, those of one rank in turns. A step that
has to wait ends as `InLine` before it is claimed, so it uses up no attempt. Call `turn` to wait for
the place and `work` again with a fresh time. A provider that asks for time holds back
everyone who wants the same model.

The [file seat](src/drive/seat/README.md) is for tests and proofs. A
replacement must pass both the Outlet seat kit and `drive::seat_test`.

### Engine receipts

To keep engine usage across restarts, give `PrivateHost::recording` a
shared `Gateway`, the output limit and an `Arc` containing
`drive::receipts::FileReceipts::at(folder)`. Use that host with
`Runner::Private`. Pass the same folder to `Sessions::at`. The default
`PrivateHost::new` continues to return usage without writing receipts.

The driver binds a fresh gateway observer to each claim. Each completed
transport attempt appends a JSON line under `engine-receipts`, including
failures, cancellations and retries. The line holds the engine, step key,
claim fence, attempt number within the claim and the full model receipt.
The receipt numbers attempts within a request. Unknown counts stay null.
When a provider declines a request before producing output, the line keeps
its reported counts with `rejected: true`. Older lines default to false.
An HTTP error reply adds `http_status` and, if the server named a wait,
`retry_after_ms`.
Skip rejected rows in all totals and when selecting the previous request
for cache comparisons. `psys_outlets::usage::total` returns `None` for
them. The private driver omits them from `Work::usage` even if recording
is disabled or writing fails. Alternative hosts must exclude rejected
counts from their returned usage.
Request and response bodies stay out of the file. Writes are serialized
across processes without syncing each line. On Unix the receipt directories
use mode `0700` and files use `0600`. Opening an existing receipt path
removes broader permissions without granting new access.

An embedding or reranking request is no model answer. `FileLanes::at(folder)`
keeps its `LaneReceipt` the same way, one line for each send, under
`lane-receipts`.

For a question the host asks without a driver, such as a judgment, wrap the
gateway in `drive::receipts::Recorded`. It appends the same lines under a
`step` that the host chooses for that one question, with fence 0, and tells
the host how many were lost.

Check `Work::lost_receipts` on every wake. It counts failed writes and
missing or unexpected measurements. The driver continues the step and
returns its usual outcome and usage. Totals can be short when this count
is nonzero, when the reader skips damaged lines or when power loss drops
recent writes. Killing the process during a call leaves no receipt for
that unfinished attempt. The loss count is local to the wake.

Offline, `FileReceipts::at(folder).read(&owner)` returns `attempts` in
append order and the number of `damaged` lines skipped. The reader does
not open a conversation. `Outcome::Quiet` means idle. After a written
step, wake again to find further work. Report failures separately.
Cancellation releases the step for a later wake with a fresh token.

## Evaluating warnings

Set `Parts::advisor` to a local [Advisor](src/advice.rs) before `Icarus::new` to
observe a session. Psyche Core installs [psys_kit::advisor](../kit/src/advisor.rs), which
works from local rules and shows each warning as an `advice` event. With a judge,
it starts a review of the answer from `assess` and adds the event when that returns. Keep callbacks local
and nonblocking. Match any prepared judgments to the session, run and journal
frontier. A child has its own key. The host controls who may see each warning.

- Before a tool decision, `object` can request a second look. Approval still
  goes through the permission gate. An objection cannot narrow or widen a grant.
- Before publishing the final answer, `assess` receives the text and tool
  result sequences from the current request. Link claims to the specific results
  they require. Report missing support or a conflict with other visible sources.
  The fallback recognizes simple execution claims in English and Korean. A claim stands if a tool
  that does more than read succeeded. A failed command still ran. "Done" is none if no tool ran, as
  the work can be the text itself.
  It cannot establish semantic agreement between a command and its output. The warning leaves the
  answer and any streamed previews intact.
- Terminal failures, exhausted limits and cutoffs produce an interruption
  warning. Waiting for a decision and an intentional stop do not.
- An automatic reduction offers the dropped exchanges for scoring. Separately,
  `Parts::unfinished` can supply the trusted outstanding work and remaining
  note allowance in tokens on each cut. Include all source revisions. The
  driver charges the same framing estimate as other notes.
  Invalid work or insufficient room fails the cut. Children receive no such notes.

Every `Site` has an advisory mode. `eligible` requires an explicit paired win
for that site, the same writing model and budget, and zero regressions. No
site automatically changes behavior when an evaluation is recorded.
