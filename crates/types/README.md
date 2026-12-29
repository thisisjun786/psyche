<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psyche-types

The run loop, permission gate, journal and model adapter share these values.
The crate uses `no_std` with `alloc` by default and has no external dependencies.
The optional `std` feature adds `Cancel::cancelled()` for callers that await
cancellation. The `psyche-outlets` crate enables it.
[The crate root](src/lib.rs) exports the public types.

## Identify a run

`Owner::new` requires a nonblank product, person and agent. The host
authenticates all three. A `SessionKey` adds a session name to that owner.
Within the owner's scope, match a reply against the entire `Ticket` so a
late reply from another run, generation, effect or attempt cannot take its
place.

`Call` pairs a numbered, revisioned act with a tool name and the exact
argument text. Preserve that text through [permission checks](../permission/README.md)
and [recording](../record/README.md). A `Call` alone grants no authority.

## Rebuild a session

* [Journal entries](src/journal.rs) start with `Entry::Opened`. Each `Item`
  carries a session sequence number, a run ID and an event. An answer and
  its usage receipt have separate entries.
* [Shared contracts](src/contracts.rs) describe model requests, replies,
  notes and engine proposals. A `SourceRef` identifies a source at a specific
  revision. Keep `Seen::ModelOnly` notes out of user views and exports.
* [History](src/history.rs) tracks what must survive shortening and restart.
  `Shortened` records the summary alongside open calls, unanswered questions
  and unknown outcomes. The original journal entries stay in place.

Rebuild `ChildHistory` from the parent's starts and settlements in order.
For each pending call, `revive` compares the recorded child with its journal.
Only a confirmed empty journal permits launch. A matching running child can
resume. For an ended child, append the proposed settlement to the parent
before calling `settle`. Propagate journal read errors to the caller.
