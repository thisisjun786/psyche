<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psys-outlets

The Core Slot includes interfaces for extensions, model calls and
storage. The default build depends only on [psys-types](../types/README.md).
The host supplies the implementations and drives the asynchronous calls.

## Serve a local session

Enable the `host` feature for the [JSONL host pipe](../../contracts/host/README.md).
Open one `host::Slot` per fresh session with the authenticated owner.
Return a run-specific `Work` handle when a prompt starts. Deliver words to
that handle and refuse them if it has closed. Return true from `stop` when
cancellation wins. Return false if a terminal event is already on its way.
Keep the slot occupied until `finish` accepts a terminal event from the core.

The [Harbor example](examples/harbor.rs) assembles a note and returns it at EOF.
A product can supply its own work without changing an engine. Keep durable
records and permission decisions in the core.

## Speak and listen

[`voice`](src/voice.rs) has two ports that any provider can stand behind.
`SpeechToText` turns a recording into a `Transcript`, with speakers if asked.
`TextToSpeech` turns words into an `AudioClip`. The host decides the voice, the
manner and the moment. Spoken words are input and approve nothing.
[`psys-model`](../model/README.md#voice) has adapters for three providers.

## Prepare requests and spend a budget

The `requests` feature holds the rules that a runtime and a model gateway must
share, so that neither depends on the other. Engines do not need it.

- [`replay`](src/replay.rs) turns a journal into the next request and
  [`wire`](src/wire.rs) into bytes. [`thinking`](src/thinking.rs) holds the
  portable setting. Nothing in them sends a request.
- [`media`](src/media.rs) holds the files of a conversation. A model states the
  types and sizes it takes with `Model::reads`, and the default is none.
  `admit` turns every other past file into a fixed line of text, so the
  conversation goes on after a change of model. Token estimates come from the
  type and size of a file.
- [`usage`](src/usage.rs) counts a send. A model that reports each attempt
  implements `MeasuredModel`.
- [`capability`](src/capability.rs) names the options of a model in five lanes
  and judges them by real output. A `Gate` gives an implementation out only
  for verified options. `psys_model::capability::Registry` stores the results.
- [`adapter`](src/adapter.rs) reports accounts and models to a product and takes
  its requests for a check or a new probe. `psys_model::adapter::RiyaAdapter`
  implements it.
- [`image`](src/image.rs) describes pictures to make or edit, and the `Jobs`
  that keep an open request until its result is known. `Mask` states which side
  may change.
- [`delayed`](src/delayed.rs) hands in work that a provider may finish hours later,
  asks for it by its `Ticket`, cancels it and deletes it.
- [`receipt`](src/receipt.rs) is what one embed, rerank, decision or image send,
  or one web search, leaves behind.
- [`budget`](src/budget.rs) has the `Allowance` a sender asks before background
  work. The host supplies the count, such as `psys_model::meter::Meter`, which
  refuses nothing because of its size. A product that wants a limit brings its own.

## Collect for training

[`corpus`](src/corpus.rs) is the port through which a part reports what it did
(`observe`) and how a person took it (`signal`). Neither waits or fails, and nothing
can be read back through it. [`psys-corpus`](../corpus/README.md) implements it.

## Keep rows and prove work

- The `rows` feature holds [`rows`](src/rows.rs), the contract between the clock,
  deliveries, messages and approvals on one side and the store on the other.
  `RowStore` saves changes together or not at all. `Settle` is what the parts do
  once with rows that came back from a backup.
- The `envelopes` feature holds [`envelope`](src/envelope.rs), what a piece of work
  gets before it starts: its door, goal, scope, criteria and when to stop.
  `Envelope::piece` refuses a piece that could do more than the whole. It also holds
  the [step](src/envelope/step.rs) that Themis reads from a method and Daedalus runs.
  [Daedalus](../harness/README.md) runs the steps on it. The core implements `EvidenceChecker` and looks for
  itself, whatever a worker reports.

## Judge a tool call

The `catalog` feature holds [`catalog`](src/catalog.rs), the names of the file, shell
and web tools and the arguments of their calls. The gate of a core reads a call with it
before anything runs, also in a core that brings its own tools and leaves
[`psys-tools`](../tools/README.md) out.

## Keep a view of the ledger

The `projections` feature holds what the engines rebuild from the ledger.

- [`canon`](src/canon.rs) lists the records of Lachesis and Clotho. An approved
  rule stands on its own with its text, scope and version, so it survives the
  conversation that led to it. Mood and closeness are changes with the version
  of their decay. `basis` names an influence from any engine and is never
  followed by a withdrawal. `canon::admit` runs in every seat before a commit
  and refuses a record that would break this.
- [`stream`](src/stream.rs) says who a record belongs to: an agent, a project, a
  person's contacts, one relation or one space. Agent IDs that start with `@`
  are reserved for them.
- [`projection`](src/projection.rs) turns records into rows. The file seat keeps
  them with `MemoryProjection`, PostgreSQL with `psys_ledger_pg::PgProjection`,
  and one reducer serves both. [`canon::older`](src/canon/older.rs) reads the records of earlier
  versions into the same rows, so nothing stored has to be rewritten.
- [`conduct`](src/conduct.rs) reads the rows of Lachesis as `Rules` for judging
  work and `Voice` for speaking.
- [`delivery`](src/delivery.rs) hands over what is due, once. `Receipts` is
  the log of what went out, such as `psys_ledger_pg::LedgerReceipts`. The clock and
  the messengers of [`psys-backend`](../backend/README.md) find what is due and can
  carry it. Muting is the business of a device or messenger.
- [`projection_test`](src/projection_test.rs) checks a seat and a store against
  one expected result.

## Extend a run

An [Outlet](src/engine.rs) names a point in a run. Implement `Plug<O>` for
that Outlet and register it in `Plugs`. The host asks Plugs for the same
Outlet concurrently and uses their answers in registration order.
Each Outlet fixes the answer type, time limit, character limit and fallback.
Reject an oversized answer in full.

| Outlet | What a Plug can return | If it fails or times out |
| --- | --- | --- |
| `Instructing` | Fixed and session instructions on first open | Do not start |
| `Opening`, `Heard`, `ActsAfter`, `Shortening` | Notes at the corresponding point in the conversation | Continue |
| `ActBefore` | No objection, a request to ask, or a denial | Deny |
| `Ended` | A hint to check for work | Continue |
| `ChildEnded`, `Stopped`, `Uncertain` | Nothing. The Plug is only told | Continue |

`ActBefore` cannot approve or rewrite a call. The host still checks permission.
On resume, use the recorded instructions and notes.

## Declare what a run cannot do without

`Opening` and `Heard` Plugs are optional until the assembly says otherwise.
Register the Plug, then declare it by its registered name:

```rust,ignore
plugs.heard.push(Box::new(recall));
plugs.require("acme.heard", Required::engine("Acme").order(1));
```

The host acts only on the declaration, never on a name it recognizes.

* `engine` is recorded with the run and named when it stops. An unfinished
  run cannot resume without it. Use ASCII letters, digits, `-`, `_` or `.`.
* `retry_ms` holds the wait before each retry. An empty list means one attempt.
* `order` ranks required Plugs. The host asks them one at a time, lowest
  first, before the optional ones. Put a Plug that marks its notes as
  delivered when it returns after the others.
* `with_worker()` says that a background worker of the engine reports through
  `Live::worker_progress`. After a crash or repeated failures, a saved answer
  stays private until that worker reports success. Do not set it for a Plug
  that works only when asked, because nothing would ever report.

Set `Declaration::recalls` when the notes are recalled evidence that a turn
observer should see. A declaration for an unregistered Plug, or for any other
Outlet, refuses the assembly.

`Stopped` comes after a stop. Its `confirmed` is false while a command or a
child may still be at work, and a later stop tells when that is over.
`Uncertain` comes when an outward action ended and nobody knows whether it
happened. It carries the call, but no way to repeat it. Only the person can
accept that risk. Both are told after the record is durable. A crash can lose
the notice, so read the record for a complete list.

`ChildIn::carry` is whatever the product gave when the child started. Psyche
records it and hands it back unread.

## Events outside a run

An Outlet belongs to a run that is open. These moments happen without one, so
they would never reach a Plug that waits in a session:

| Moment | Where it belongs |
| --- | --- |
| The day begins or ends, a long silence, waking up | `Worker::wake_at` asks to be woken at a time |
| Coming back after being off | A new scan by the `Worker`, which reads what it missed from `Past` |
| Something was learned or forgotten | `Commit` writes and withdraws the record, and `fallen_since` tells what fell |
| A feeling changed, or something happened in the World | The engine that owns the state commits it through its `Worker` |

What such work leaves behind reaches the next conversation through `Opening`
and `Heard`.

## Try an Outlet before it is a promise

An Outlet with `TRIAL = true` may change or go in any release. A host refuses
a Plug in it unless the product asked for that Outlet by name:
`plugs.allow_trial("outlet.name")`. No Outlet is on trial now.

## Check a Plug

`plug_test::broken` takes a way to make the Plug, a way to make its input and
the expected answer. It returns the rules that the Plug breaks, and an empty
list for a sound one. It checks the name before and after a call, equal answers
to equal input on fresh and reused plugs, the time and character limits,
cancellation, an answer dropped half way, and that
an `ActBefore` Plug leaves a standing objection in place. A cancelled call
or a call past its deadline may return `PlugError`. Panicking or hanging
in either case fails the test. Implement
`plug_test::Bench` instead of the tuple if the Plug needs a runtime of its own.
[repair_shop](examples/repair_shop.rs) is a whole Plug that uses nothing but
this crate. Test it with `cargo test -p psys-outlets --example repair_shop`.

## Compare contracts

[contracts/outlets.json](../../contracts/outlets.json) lists every Outlet with
its fields, limits and fallback. A test fails when the file and the code
differ. Write it again with
`cargo run -p psys-outlets --example contract > contracts/outlets.json`.
With the path of an earlier file the same example prints what changed and
which part of the [release number](../../docs/development/versioning.md) rises.
It cannot see that a field with the same name and type now means something else.

`Cx::utc_offset_min` gives the person's local offset at `Cx::now`, in
minutes ahead of UTC including daylight saving. It can change between
calls in the same session. `At` remains an instant for ordering and deadlines.

## Connect the host

* [Past](src/past.rs) lists ended runs in end-time order and reads a
  particular revision of a run. The reader includes model-only notes and
  recorded act outcomes, skips withdrawn lines and takes no writer lock.
  Each `Line::utc_offset_min` belongs to that line's recorded instant.
  For example, Korea is `Some(540)`. For either offset, `None` means
  unknown. Use zero for date calculations when the offset is unknown.
  A caller can identify another speaker with `By::Other(String)`. The
  supplied name carries no authority to speak for the person or agent.

* [Model](src/model.rs) separates preparing bytes with `Model::wire` from
  sending them with `Model::send`. The returned `Answering` stream must
  reach `Piece::End` before any call can run. `Model::diagnostic` names a
  failure by a fixed text that is safe to record. Wrappers pass it through.
* [Embed](src/embed.rs) turns stored text or queries into vectors with a
  host-selected model. `Embedding::similarity` refuses vectors of another
  model or size.
* [Rerank](src/rerank.rs) scores documents against one question. `reads` tells
  whether the model knows their language, and a wrapper has to pass it on. It is
  separate from [typed judgments](src/judgment.rs), which return probabilities.
* [Relevance](src/relevance.rs) scores the lines of one text for a reader's
  task. `None` means that nothing was learned, so keep every line.
* [`retry::longest_wait`](src/retry.rs) reads how long a provider asks to be
  left alone from the usual headers.
* [Store](src/store.rs) opens a session and issues a `Writer`. Each append
  checks the writer's fence and the expected last line, then persists the
  whole batch atomically. After `StoreError::Unsure`, reopen and read the
  session before continuing. [FileStore](../record/README.md) implements this interface.
  A store that supports physical erasure attaches `Purge` to its issued
  writer. Wrappers pass the writer through or use `Writer::take_token` to
  transfer that capability to the staging token.
* [Worker](src/run.rs) selects a step. The driver claims it before asking
  `Host::private` to run any requests. `Worker::read` turns the answers into
  a batch of proposals. `Todo::Ready` supplies a batch without a model call.
  When the worker is quiet, the application's background loop calls
  `Worker::wake_at` with the owner and the time used for the last scan.
  Return `Ok(Some(at))` to check again at that wall-clock time, or leave
  the default `Ok(None)` to wait for a wake signal. An earlier signal
  interrupts the wait and starts a fresh scan.
  `Arrival` is what the host records beside accepted words: whether the run
  needs its world and whether a resident took part.
* [RecordReader](src/commit.rs) reads committed records, finished steps and
  withdrawals. Give it to a Plug or worker that only reads. It cannot be
  turned into a `Commit`.
* [Commit](src/commit.rs) extends `RecordReader`. It lets the core recheck the claim and source revisions
  as it writes all proposals and marks the step complete. Use `done` to find
  finished steps even after withdrawal. Use `read` for content that remains
  available. [The conformance helper](src/seat_test.rs) reports which rules
  a `Commit` implementation breaks.
* [DriverSeat and SessionSeat](src/seat.rs) add the give-up streak and
  withdrawal. A storage adapter implements them without a runtime. Check a
  `DriverSeat` with [driver_seat_test](src/driver_seat_test.rs) as well.

## Check a commit seat

Pass a factory for a fresh `seat_test::Bench` to `seat_test::broken`.
`reopen` must preserve the same data across a simulated restart. Override
`block` if the seat requires an async runtime. A passing seat returns an
empty list. [The seat test](tests/seat.rs) pairs each of the 31 checks
with a distinct fault in the [in-memory seat](tests/common/mod.rs).
One fault can trigger more than one diagnostic.

A hold ending exactly two hold periods from now still stands. Beyond that
point a replacement can claim the step after a clock rollback, and the
old fence must fail. At commit, check both `Step::basis` and
`Proposal::made_from`. After commit, only `made_from` carries withdrawals
forward. A withdrawn hint used only in `basis` leaves the record readable
and usable as a source for later steps.

The in-memory seat interrupts a write after staging its first record.
`Bench::interrupt` normally drops a pending write at its first suspension.
Override it to inject a storage failure. The FileSeat suite also kills a
writer during a batch and reopens the file.

## Follow a seat

Records take consecutive seat numbers in proposal order. `Written` and
`Already` give the same list even after withdrawal. An empty step consumes
one number and returns an empty list. `done` gives each key once at the
last number its step took. `Step::seen` compares against the most recent
such number for the engine and owner, including empty steps. Reading up
to that number includes only standing records from the steps seen.

Track `fallen_since` with a separate cursor starting at zero. Each outside
withdrawal and each record that falls gets one permanent number. Continue
after the last number returned. Always check `fallen` before use because
the index can lag behind the seat.
