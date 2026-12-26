# Conversation records and sessions (`talk`)

The [imported talk modules](../../core/src/talk/) keep session lines, separate a person's words from quoted data, and supply records to memory. [Psyche Core is planned](../../README.md#what-exists-today). Products own conversation routing, dispatch, and client APIs. The [runtime protocol](engine.md) describes the frames exchanged with `psyche-agent-runtime`.

## Owner input

The [runtime input](engine.md#owner-input) separates `say.text` from `say.images`. A stored message can contain more than the person typed. [`core/src/talk/said.rs`](../../core/src/talk/said.rs) separates three kinds of text for consumers such as [`remember` and the person refiner](pages.md#whose-words-a-line-rests-on).

| Field | Source |
| --- | --- |
| `words` | The person's `text` parts from `native.input.parts`, in order and joined by a blank line, or their answer to a card. |
| `asked` | The question the agent wrote on the card. |
| `attached` | Quoted text from files and fetched pages stored alongside the person's words. |

An empty set of text parts means the person typed nothing. For older rows without the text of those parts, the reader falls back to the stored content. A withdrawn card answer supplies no words. A number that selected an option stands for that answer. Otherwise it remains a number.

[`quoted.rs`](../../core/src/platform/quoted.rs) wraps outside text in `<external-data>` with its source, date and origin. It marks each line as quoted data so the text cannot pose as a new instruction. Forwarded text stored as `speaker = 'outside'` has grade `external`. It supplies no evidence of the person's preferences. An attached image can still contain visible secrets. Text masking does not remove them.

## Turn lifecycle, steering, compaction, and crash recovery

The following distinctions matter when a product connects its turn queue to a session.

- **Message identity.** In the original integration a repeated message ID identified the same delivery. `retry_of` identified a new attempt at an earlier instruction. `talk.same_instruction` groups linked retries so they count only once when [learning a habit](pages.md#habits-from-repeated-corrections-memoryhabits).
- **Steering.** A message that joins a running turn keeps that turn's [model and reasoning effort](model-uses.md#conversation-model-lifetime). Persist the message before acknowledging the steer so a crash cannot lose acknowledged input.
- **Queued edits.** The [queued edit migration](../../crates/storage/postgres/migrations/0360_talk_queued_edits.sql) records holds in `talk.queued_edits`. The original dispatcher waited for a save or cancellation before starting a held turn. The [request parts migration](../../crates/storage/postgres/migrations/0361_talk_request_parts.sql) keeps outstanding parts and their revisions separately. A completion for an older revision cannot settle a changed request.
- **Session lines.** [`kept.rs`](../../core/src/talk/kept.rs) persists `line` and `rewrite` events in order before passing on later reports. [`lines.rs`](../../core/src/talk/lines.rs) commits the `talk.session_lines` rows and the messages derived from them in the caller's transaction. A fresh session keeps only derived messages and scopes their IDs to the turn.
- **Reply boundaries.** [`split.rs`](../../core/src/talk/split.rs) splits a streamed reply at `[next]` outside code and can split at blank lines between blocks in a turn the person opened. A possible bare marker such as `[read]` waits until the stream establishes whether a tool call follows.
- **Stop.** After `Handle::stop_to_sent`, the session passes no more pieces and cuts each stored answer to the text already passed on. A line whose write stalls beyond `STOPPED_KEEP` (one second after the stop or the start of the write, whichever came later) is dropped with everything after it. See the [stop frame](engine.md#frames-the-core-sends).
- **Conversation records.** [`records.rs`](../../core/src/talk/records.rs) reads messages and refinement state in the same snapshot. Forgetting a message withdraws it and its dependent records in the caller's transaction.
- **Recovery.** `CoreLock::take` in [`store.rs`](../../core/src/store.rs) acquires the exclusive store lock and runs `talk.recover_turns()`. An unfinished mutating call whose dispatch was `sent` or `unknown` and which lacks a result must be treated as `outcome_unknown`. See [crash recovery for unfinished tool calls](engine.md#crash-recovery-for-unfinished-tool-calls).

### Pre-send reply checks

[`presend.rs`](../../core/src/talk/presend.rs) defines the check boundary. When a reply needs a check, no fragment, history text, session line, notice, or completion event reaches the client or store before the check passes. The session buffers lines and rewrites from the first non-empty assistant message. For checks that cover only replies without tools, the first tool call ends the hold and drops the words held before it. The call and its result can then be stored.

The [bond reply guard](../../core/src/talk/bond_guard.rs) requires an explicit `ok` from the judge. A `cruel` or `unheld` verdict discards the draft and allows one retry without the mood and inner layer. A second such verdict holds the reply back. A default verdict counts as unavailable. Unchecked text stays private. See [per-request private state](world.md#per-request-private-state-slot).

### Compaction

[`memory` builds one summary tree](pages.md#context-and-memory-model) per conversation. The original integration used two thresholds. At `prompt_tokens >= 2/3` of `context_window`, the [summary refiner](pages.md#background-refiners) could cover the next range ahead of time. At `3/4` of the window or when the conversation was stale, the caller requested `Summary::compressing` before launching the runtime. A claim expires after 60 seconds. Compaction waits up to four seconds for a live claim on the same range before taking over.

Place only the contiguous prefix of live covered turns and its root summaries in `talk.conversations.summary`. A gap opened by forgetting must be carried raw or covered again. The original integration emitted a `compaction` session line and refreshed the [frozen briefing](pages.md#frozen-session-briefing). Forgetting a turn that contributed to the placed summary clears the summary and marks the conversation stale.

## What was recorded about a failure

[`failure.rs`](../../core/src/talk/failure.rs) distinguishes `refused`, `unreachable`, `limit`, `ended_early`, `repeated`, and `store`. A limit can include a reset time. A provider's error message can repeat private request text, so the recorded detail keeps the HTTP status, message size and the core's interpretation of the failure. A turn found interrupted on startup does not by itself establish why it stopped.

## Two-axis request routing and kind labels

The original integration selected [Larnax workflows](../../crates/method/workflows/) by execution method (`how`) and an optional work target (`what`). When only the method was clear, the target stayed open. Guidance for editing cannot turn a request for review into permission to edit. [Permissions](permissions.md) govern approval independently of the method selected.

## Message destinations

[Products own conversation destinations](../../README.md#what-belongs-here). A change of lead applies to the next message that names no agent. A message already addressed to an agent stays with that agent. If access disappears, prevent delivery elsewhere. When a receipt is lost, reconcile the original request before retrying with the same identity. Receipt, use of an instruction on the next run, and the final result are separate checks ([#793](https://github.com/lina-system/lina/issues/793)).
