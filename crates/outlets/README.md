<!-- SPDX-License-Identifier: MIT -->
# psyche-outlets

This crate defines how a host connects a run to extensions, a model and
storage. It depends only on [psyche-types](../types/README.md). The host
supplies the implementations and drives the asynchronous calls.

## Extend a run

An [outlet](src/engine.rs) names a point in a run. Implement `Plug<O>` for
that outlet and register it in `Plugs`. The host asks plugs for the same
outlet concurrently and uses their answers in registration order.
Each outlet fixes the answer type, time limit, character limit and fallback.
Reject an oversized answer in full.

| Outlet | What a plug can return | If it fails or times out |
| --- | --- | --- |
| `Instructing` | Fixed and session instructions on first open | Do not start |
| `Opening`, `Heard`, `ActsAfter`, `Shortening` | Notes at the corresponding point in the conversation | Continue |
| `ActBefore` | No objection, a request to ask, or a denial | Deny |
| `Ended`, `ChildEnded` | A hint to check for work, or an acknowledgement of child completion, respectively | Continue |

`ActBefore` cannot approve or rewrite a call. The host still checks permission.
On resume, use the recorded instructions and notes.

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
  reach `Piece::End` before any call can run.
* [Posts](src/posts.rs) keeps what the person writes for everyone in a
  made-up world to read, and takes it back.
* [Embed](src/embed.rs) turns stored text or queries into vectors with a
  host-selected model. Compare vectors only within the same model name.
* [Store](src/store.rs) opens a session and issues a `Writer`. Each append
  checks the writer's fence and the expected last line, then persists the
  whole batch atomically. After `StoreError::Unsure`, reopen and read the
  session before continuing. [FileStore](../record/README.md) implements this interface.
* [Worker](src/run.rs) selects a step. The driver claims it before asking
  `Host::private` to run any requests. `Worker::read` turns the answers into
  a batch of proposals. `Todo::Ready` supplies a batch without a model call.
  When the worker is quiet, the application's background loop calls
  `Worker::wake_at` with the owner and the time used for the last scan.
  Return `Ok(Some(at))` to check again at that wall-clock time, or leave
  the default `Ok(None)` to wait for a wake signal. An earlier signal
  interrupts the wait and starts a fresh scan.
* [Commit](src/commit.rs) lets the core recheck the claim and source revisions
  as it writes all proposals and marks the step complete. Use `done` to find
  finished steps even after withdrawal. Use `read` for content that remains
  available. [The conformance helper](src/seat_test.rs) reports which rules
  a `Commit` implementation breaks.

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
