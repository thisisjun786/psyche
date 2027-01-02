# Compaction

Choose what stays in a long conversation without editing the journal. An
interactive assistant and a batch investigator can use the same policy. The
runtime owns the session lock, the model, cancellation and durable appends.

1. Call `plan` on the session's typed items, the budget and trigger, and
   a token cost function. Charge a `Placed` event for the actual message it
   places. The lower-level `plan_groups`
   selects the boundary from visible groups in journal order.
   A group includes the entire assistant call batch and all its results. Charge
   the cost of opaque reasoning too. Flag unresolved groups with `Protect`.
   `OpenCall` means an incomplete batch. Wait for a result or record the
   interim sentence before shortening. Use `Pending` with all outstanding
   call IDs once interim results exist. These complete exchanges stay
   protected until the named messages arrive. Later settlements clear
   protection for future cuts only. Never remove an existing anchor in replay.
2. `Budget::new` reserves 16,384 tokens. Automatic shortening starts above the
   remaining window. Keep up to 20,000 recent tokens or half the available
   budget, whichever is smaller. Keep the newest group and all protected
   groups even if they exceed that target. The host supplies actual usage
   including settings, instructions, previous summary and notes.
3. `Reduction::request` appends one user message to a copy of the current
   replayed request. It keeps tools, instructions, affinity and effort.
   Accept only complete text. Never dispatch a tool requested by a summary.
   Discard a failed, cancelled or stale attempt. `Manual` carries optional
   focus text. A pending child still uses a model handoff. `finish` records
   its ID even if the model omits it. For length rejection use `recover`
   as described below.
4. Check `through` against the current journal and discard stale answers.
   Call `Reduction::finish` with the answer and verbatim shortening notes.
   Append the returned `Shortened` through the record crate. The cut is
   inclusive. The model crate replays the summary, notes, protected exchanges
   and later appends. History reads the originals with visibility filtering.
5. Use `Inputs::collect` on the items supplied to the summarizer, including
   the prior summary with its sources. Ask the seat for fallen sources before
   each request, including on resume and fork. On uncertainty stop sending.
   `refresh` supplies clean original inputs when a summary must be regenerated.
   Record `Withdrawn` and its replacement before sending again. Recheck sources
   if they may have changed during generation. A source repeated independently
   in user, model or tool text can still appear. Start a new session to leave
   that text behind. `fork` selects a complete visible prefix. The record
   layer copies it to a new key with the original affinity.

## A summary model that cannot read the whole

If the window of the summary route is known to be too small for the prompt, or the model refuses the
length of an automatic or requested summary, the live driver reads the front in parts that fit. Each
answer stands before the next part. A call stays with its results, and an exchange that is too large
alone is read as text in several parts. Every refusal halves the part. Only if no part gets through
does the cut keep what was read so far and a short excerpt of the rest. Each part has its own receipt,
and the cut happens once, after the last one. No summary is prepared early on such a route.

A requested summary is always planned. An automatic one needs a complete answer since the last cut, or
a message after a run that ended without one, so a message larger than the window leaves with the next.

## Preparing a summary while the conversation goes on

With `Parts::early_summary` (on by default) the live driver starts the next
summary at three quarters of the trigger, beside the request that crossed it.
Both read the same cached prefix. Nothing waits for the summary, and its text
stays in memory until a cut is due, so the prefix is not given up early.

- The cut covers only what the summary has read. Words, answers and tool
  results since then follow it unchanged and in order. `Reduction::renew`
  works out again which calls still wait and which results are shortened.
- A withdrawal, another cut or a change of model since then discards it. The
  driver checks this on the session writer, after it has recorded the
  withdrawals of the seat. Stop and close cancel it and wait for its receipt.
- If a cut is due and the summary is not ready, the request goes out while
  there is still room for an answer. Only then does it wait.
- After two calls without a cut, or if too much has come since, the
  conversation waits for a summary of its own like before.

Its receipt has the request number `Receipt::BESIDE`. Replay ignores it, so it
can be recorded between any two entries. A prepared cut gives `PREPARED` as its
reason. A host that asks once and leaves should turn `early_summary` off.

`Parts::excerpts` can keep exact words beside each summary, prepared or not.
It gets the journal, the cut and a character limit, and names a source for
each note. Notes without a source, with withdrawn text or over the limit are
left out. The rest falls with its source like any other note.

`Parts::relevance` fills the room that these leave. While the summary is
written, the host's scorer judges what the person and the model wrote before the
cut, at most the newest 256 KiB. A passage counts `0.82 * score + 0.18 * recency`,
and a long one slightly less. The best stay word for word in at most 8,000
characters, each with its own line and everything its turn had
read as sources. A withdrawal that arrives in between is checked again before
the cut. The cut waits at most five seconds from the start of the summary call,
and without scores it is the usual one.

## Comparing arrangements

`compare::record` reads one finished journal and returns the cache read, cache
write, plain input and output of the conversation, of the used summaries and
of the discarded ones. It adds the time a ready request waited, the cache read
of the first request after each cut, and how many probe questions were still
answered after the last cut. Play the same conversation once per arrangement
and compare the records. `crates/runtime/tests/early_summary.rs` does so with a scripted model
for a prepared summary against one that is waited for, and for the conversation's
own model against a cheap one without a cache. Prices and quality of real models
need live runs.

## Evaluating retention and carrying unfinished work

After a successful plan, use `Reduction::candidates()` for the unprotected
exchanges about to leave the tail. Resolve only their listed lines against
the same snapshot, respecting visibility and masked result views. Match a
bounded batch of advisory values by first sequence with `score_retention`.
Return `None` for missing results. Values outside 0–100 are ignored. Scores
have no effect on planning, the request, retained notes or permission.

After `finish`, pass the pending shortening record and current host-verified
work to `retain_unfinished` once before recording each cut.
Include already masked obligation and evidence text and all contributing
source revisions. Use an empty source list only for source-free work.
Pass remaining token room after reserving the summary, fixed costs, other
notes, protected exchanges and tail. Charge framing too. Discard the attempt
on error. The live driver instead keeps what fits and counts the rest, so a
long list never ends a session. Omit settled work on the next cut. These model-only notes survive
even if the model misses them. Replay and rebuild use the recorded
notes and their withdrawal rules.

## When a request exceeds the window

Pass `recover` the full journal and `Accepted` from the last successful
request. Replay the journal through its inclusive `through` sequence using
the same model settings. Give `room` after subtracting that request and
the output reserve. Measure the appended prompt including framing. Send
only `Recovery::request()` when present. Its front is the accepted request.
The cut ends there, leaving later exchanges in the original tail.

If the accepted request is unavailable or lacks room, pass the original
`Err(ModelError::TooLong)` to `finish`. If the summary request itself fails,
pass its error. Only a length refusal selects the local notice, prefixed by
the prior summary verbatim. Other errors propagate. Check `through` against
the writer before recording. A repeat without new conversation work returns
`StillTooLong`. The lower-level `plan_groups` takes `previous` for local fallback.

Inspect `views()` on the reduction returned by `plan` or the recovery
returned by `recover`. Each pair holds the journal sequence number of
the result and a half-open byte range into its masked tool text.
`finish` moves those exact ranges into
`Shortened.views`. Model replay applies them directly on every reopen.
Retained tool results share 16 KiB, up to 4 KiB per result at a UTF-8
boundary. A short result leaves its unused part to the long ones. Shell output
and results that were stopped or have an unknown outcome keep their end, which
names the error. Any other result keeps its start. A range that an earlier cut
recorded moves only if it no longer fits. The journal keeps the masked originals.
Results with the same call ID keep independent ranges on either side of the cut.
With `Shortened.marked`, replay says at each shortened result how much is left
out. Records without it keep their exact bytes. The handoff names `look_back`
only in a session that opened with it. Automatic cuts use this rule when retained groups
exceed two thirds of the trigger. `Plan::short_views` supplies token targets
for cost simulations.

## Rebuilding a summary larger than the model window

The host freezes the affected original range through the previous cut.
Include all original groups in order, even those omitted by earlier cuts.
`Fold::new` takes the full shared item list and ignores prior summaries and
later conversation items. Give every visible line a conservative token cost
including framing. A mixed-source note disappears as a whole when any one
source falls. The fold counts surviving lines only.

`fold::surviving_groups(items, through, fallen)` selects the original
sequence numbers through an inclusive boundary, grouped in journal order.
It also works before the first cut. Pass the full journal so later
withdrawals are visible. `Fold::groups()` borrows the same selection for
the current rebuild. A `Placed` sequence refers to the original arrival.
Keep the item snapshot alive for the fold. The cost callback must charge
each tool result for its supplied `view` into the text, including
framing. The fold calls it again with smaller ranges when necessary.

1. Query `fallen` for the entire range. Pass the result to `Fold::new`.
   Rebuild this view after a crash or any change in the answer. Do not
   dispatch on an uncertain answer. Serialize this work with the session
   writer. Never resume a different cut, session or model's checkpoint.
2. Get `saved` from `session.rebuild_progress(target).map(|i| &i.event)`.
   Call `resume(saved, available, measure)` with the input budget
   remaining after fixed settings, prompt and output reserve. `measure`
   counts the previous summary and the optional shortening notice, each
   with its framing. The fold checks
   the cursor and cumulative source set against the surviving originals.
   A stale checkpoint starts again from the beginning without its text.
3. For `Step::Ask(piece)`, use `piece.previous()` if any and load
   `piece.items()` by journal sequence. Supply `piece.views()`, keyed
   by result sequence, to the model input builder
   for this private piece and append `piece.notice()` when present to the
   handoff instruction. Never execute calls from an answer. On a length
   refusal use `piece.too_long()` and send the smaller piece. A single
   oversized exchange stays together. The fold halves the longest tool
   result range, respecting UTF-8 boundaries, until the piece fits. It
   preserves a shortening notice in the checkpoint and final text.
   `TooLong { first }` means even removing the available tool text cannot
   make progress. Report the group without advancing.
4. Check the seat again before accepting a complete answer. Call
   `piece.finish(text, &fallen)` and sync the returned `Entry::RebuildProgress` before
   proceeding. `Withdrawn` discards an in-flight answer. Reopen the view
   whenever the set changes, including when it affects a later piece.
5. `Step::Done` returns a shared `Shortened` with the original anchors,
   source revisions and surviving notes. Model replay restores protected
   groups and the unchanged tail. Recheck sources and use `record_batch`
   for the withdrawn revisions and replacement together. All-withdrawn
   input needs no model call.

### Private journal item

`RebuildProgress { target, upto, summary, from }` belongs in the versioned
session journal. `target: u64` is the inclusive sequence number of the
`Shortened` item being replaced. `upto: u64` is the inclusive last original
line ID of the last processed group. `summary: String` holds the completed
answer and `from: Vec<SourceRef>` holds the sorted, unique source revisions
consumed so far. A withdrawal matches the exact ID and revision.
Use the latest synced progress for that target only until its replacement
is recorded. A crash before sync may repeat the model request. A crash
after sync continues at the next whole group. The host never includes the
entry in model history, user history, exports or forks. Only its validated
summary text can be input to another rebuild piece.

Run `cargo test --locked -p psys-runtime --lib compact::`. The tests cover repeated cuts,
protected groups, damaged frontiers, focused shortening, overflow and withdrawal.

Design references include the pi compaction guide, senpi's compaction and
context reduction frontier, and the existing agent runtime's cut point tests.
No implementation code was copied.
