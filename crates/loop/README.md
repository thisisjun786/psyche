<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psyche-loop

`Run::on` takes one event and returns ordered decisions. The host supplies time,
the model, permission checks, storage, children and tools. The loop uses `core`,
`alloc` and `psyche-types`. It has no executor or clock.

* Finish each `Write` durably before continuing. Start consecutive `Run` effects
  together. Only reads can form a batch. Keep results in act order even if
  completion events arrive in a different order.
* A person's answer triggers another judgment. A fresh question or uncertainty
  invalidates that approval and advances the revision. While parked, wait for
  an answer, child result, message or wake without holding a worker.
  When checking an earlier unknown outcome, consult `Run::accepted_risk`
  for this act and revision. A yes to that specific risk suppresses the
  repeated warning. Always apply the permission policy and Plug vetoes.
* Give each `Said` a stable `MessageId`. Record `Immediate` words before
  interrupting the stream or cutting the whole running tool batch. Wait for
  the matching `Gone` before preparing another request. Check a confirmed
  outward interruption and retain its output. Only `Found::Not` establishes
  that it did not happen. Never retry an interrupted action automatically.
  Keep open questions and approvals for unstarted work. `Boundary` preserves all
  calls in the current answer. `FollowUp` waits for an otherwise final answer.
  Any delivery wakes a parked run. At `Prepare`, use `Run::reading` to select
  one message. Deduplicate by id on replay. Only a successful model response
  moves the id from `unread` to `consumed`. On a non-answer ending, retain
  `unread` in the durable record and handle `ReturnUnread` by id.
* Include child results and refusals recorded through `Ready` in the request.
  If either arrives while the model is answering, a plain answer counts as a
  turn but cannot finish the run. Once pending work settles, the loop prepares
  another request or ends with `Limit` if the turn budget is exhausted.
* `Later` spends a retry and schedules a wake. An overflow summary shares
  that budget and waits in `Compacting`. Restart rearms the wait. Immediate
  words stay queued for the request after the cut. Only the matching wake
  reissues `Compact` while waiting. `Fatal` ends the run unless
  pending work needs to survive. In that case `ReportFailure` tells the
  host about the failed attempt. `CutOff` discards every truncated call and
  ends the run. `TooLong`
  requests compaction once between successful responses, even with zero retries.
  Store the compacted context and reason before reporting `Compacted`. Reuse
  the result for the same attempt if recovery reissues `Compact`.
* `Run::restore(limits, events)` replays owned events without dispatching
  anything and returns the run and the final transition's decisions. On
  restart, send `PowerOn` to that run. Dispatch the recovery decisions only.
  An interrupted outward action needs a confirmed stop before a check.
  Report `Found::Not` only if the action cannot arrive later. Preserve
  uncertain outcomes across runs. `Stop` issues `Cut` before any write, even
  when the disk is full. `TellStopped` requires confirmed termination. Exhausting
  the crash budget during cancellation ends with `StillRunning`.
  On a stopping restart dispatch `Checkpoint` using `Shutdown::execute`.
  It saves the death count or terminal state before cutting and still cuts
  if saving fails. Exceeding the ordinary crash budget enters `Stopping`.
  Only a confirmed exit ends that path with `KeepsDying`. Otherwise report
  `StillRunning` and list `Run::survivors`. After the previous worker is
  confirmed gone, rejudge an unfinished read at its original revision.
  A recorded yes stays bound to the same read. A new veto still applies.
  While waiting to retry, deliver queued boundary input before follow-ups.
* Capture `all_deaths` and the issued effect when dispatching work. Pass both
  to `worker_reply`. Return the number from `Cut` or `Shutdown::cut()` in
  `Gone`. Replay derives the same cut numbers from the recorded transitions.
  An earlier interrupt cannot confirm a later stop in the same generation.
  For a run already ended, use `terminal_notifications` to recover unread
  message IDs and a confirmed stop without cutting again. Deduplicate
  notifications by run and message ID.

## Checks

Run `cargo test -p psyche-loop` for transition tests, overlapping worker threads,
six bounded searches, six repeated-crash scenarios, and the following checks.

```sh
cargo test -p psyche-loop --test mutations compile_boundaries -- --nocapture
cargo test -p psyche-loop --test mutations all_twenty_rules_have_witnesses -- --nocapture
cargo test --release -p psyche-loop --test explore full_search -- --ignored --nocapture
```

The boundary test first compiles the unchanged library, then requires compiler
errors for clock access, tool access and a state missing from recovery. The
mutation test builds 18 altered loops and two altered environments with the
active `rustc` in temporary directories. It runs them serially and checks each
diagnostic against the expected violation. Compiling the explorer for every
variant accounts for much of the default test time.

The default graph allows up to two acts and one crash, with midway input in
the model failure case. Separate tests cover all reply orders for two cuts, changes of policy, crashes during
stop and all nine ordered pairs of delivery modes across durable prefixes.
The release search also allows midway input in the
mixed, parallel and child cases. The six full bounds for acts and crashes are
respectively (1, 2), (2, 2), (3, 1), (2, 1), (1, 2) and (1, 4). The fifth
case crosses two runs. Both searches allow three turns and one retry. They
check every reachable edge and trace predecessors from terminal states to
detect states that cannot finish. The full graph spans millions of states.
Cases run sequentially to limit memory use. Use the release command nightly.
