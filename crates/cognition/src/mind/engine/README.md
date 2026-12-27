<!-- SPDX-License-Identifier: MIT -->
# Moirai in the cognition engine

`Engine` reads closed conversations and proposes records. The host owns the
original lines, permissions and model calls. The commit seat stores the
records and receipts. The search index can be rebuilt from the journal and
the surviving records.

## Connect a host

1. Authenticate the owner. Start the seat with `engine::NAME` and restrict
   writes to the owner's engine and its record kinds. Supply stable source
   IDs and revisions through `Past`. Keep quoted text available at its
   original UTF-8 byte offsets until withdrawal.
2. Construct `Engine::new(seat, past, view, model)` and share clones between
   the worker and the `Opening`, `Heard` and `Ended` plugs. Register optional
   thoughts with `with_thought`. `Ended` requests a wake. The host must
   schedule it and drive `Worker` until quiet.
3. Use the runtime `Driver` or claim each selected step, verify its basis
   before sending, and commit the proposals under that lease. A receipt
   prevents replaying the same committed step. A process can still die
   after sending a model request and before recording its answer.
4. For direct queries, call `follow`, then `recall_view`, and pass the seat
   in `Query`. A raw index can still contain a claim while withdrawal is
   being applied. The plugs check sources again before publishing.
5. Before replay or compaction, discard any note with a withdrawn `from`
   reference. Call `restore` with the retained notes, or `restore_with_ranges`
   to include original lines still visible in the request.

The [Icarus test](../../../../../tests/moirai-kit/tests/support/mod.rs)
shows the host connections with a file seat and an in-memory index.

## Revise part of a conversation

Advance the stretch revision and the revision of each changed line. Keep
unchanged line IDs and revisions stable. A new line ID can replace an old
one when the old line is absent from the revised stretch. Register changed
sources with the seat to fence work already in flight. Call `follow` before
reading. It retires the old quotations and dependent records from the view,
including mixed-source pages, while keeping unrelated record numbers.
The index remembers the revision of an empty stretch so that a delayed
writer cannot restore the deleted lines. After a reading or page loses
evidence, the next worker can rebuild it from the surviving claims even
if no new claims arrived. Withdrawal applies to every revision of an ID.

For an older index without stretch identities, the first follow matches
lines to the complete journal by session and source. It attaches stretch
identities to survivors and retires missing lines from those sessions.
Supplemental rows in sessions outside the journal remain independent.

Before a reading or page is proposed, the worker traces its parents and
checks quoted ranges against the journal again, including on resumed turns.
The journal must serve those originals at the requested revisions.

## Bind writers to the same ledger

Keep the unrestricted seat in the host. Bind each role to the authenticated
owner with `Role::writer`. The present loop reads only. The past loop writes
claims, derived memories and their bookkeeping. The future loop can append
only `Method` events under the method prefix. All three share `engine::NAME`,
so an edit advances the same receipt cursor for every reader.

Keep the selected step's `seen` cursor when claiming it. For parallel past
work use `authority::publish_past`, which can renew a lease across independent
peer results. On `Changed`, discard the proposal and select again. Reusing
the engine lets it read the new receipts and records since the last selection.

Read advice with `Engine::suggestions`. Method events stay outside the search
index. Advice based on a reading, even indirectly, needs a tentative reason
and a positive idle lifetime. Append `Used` only when the method was applied
and `Refuted` when disproved. Reading or replaying a suggestion never renews
it. The host decides when to propose and apply methods.

## Build a private peer card

A tutor and a writing assistant can use the same worker. The host binds
`peer::Dreamer::new(owner, now)` to a background pass with `with_dreamer`.
Supply the allowed original sessions, whether each permits observation of
others, and the exact line revisions of witnessed experiences. Each needs
a stable event ID across retellings, a target (the observer or the person)
and the UTF-8 byte range explaining the response. Only authorize direct
person lines with that evidence. Unknown origins, visit counters and
copies cannot establish independent experiences. Keep IDs opaque and
stable. Omit the policy to disable both reasoning and card delivery.

After extraction, drive the same worker and past writer. Allow the
`mind_deduction` and `mind_peer` record kinds in the host. One private
request draws an observation from one verified passage. A second infers
a pattern from the latest 2 to 32 independent observations on the same
topic and facet. Each step has its own receipt. An invalid answer
leaves the previous stage intact. Raise `retry` on a later pass after
the driver exhausts its attempts. A successful empty answer settles
that input. Fresh evidence changes the induction key.

Call `peer_cards` with the authenticated owner, host-selected audience and
knowledge cutoff. Only the answer audience receives separate self and
person cards. Keep these interpretations out of search, instructions,
work and permission decisions. Recheck the seat records and source
revisions before dispatch. An edit supersedes prior evidence for the
affected topic. Removing a session invalidates entries that depended on
it and permits fresh induction from survivors. Restore the seat and its
withdrawal log before opening a restored view. The answer outlet still
needs host integration and relevance filtering.

## Recover from an embedding model change

`Heard` and `Opening` still index new text when the configured model name
or dimension differs, or the view contains vectors of unknown origin.
Neither plug embeds a question or stored text in that case. Word, time
and link recall remain available. `Engine::path_counts().embedding_mismatch`
counts affected note attempts across engine clones. Storage errors still
propagate. Background `follow` returns an error after indexing the text
so the host can arrange recovery. Neither path clears the view.

Restore the original model to reuse its vectors. To switch models, or if
the existing vectors have no recorded model, build a fresh view from the
same seat and `Past`. For a dimension change use a new PostgreSQL database
configured for that dimension. Run `follow` for each owner with the chosen
model until `missing_vectors` is zero, then move readers and writers together.
If reusing a compatible database, first stop all users of the projection,
call `View::clear` for the affected owner and reopen the engine before
replaying. Keep the seat and original conversations intact.

## Correct a claim

Follow the seat and call `Edits::list` starting at zero. Continue from
`after` even across an empty page. Refresh on `Changed` and follow again
on `Behind`. Show the selected claim's evidence and any undecided peers.
Correct the sources of a reading or page.

Persist a fresh single-line stretch containing the person's words and a
pending intent with the target sequence, listing cursor (`through`) and
optional validity interval. Register the sources. Make the stretch available
through `Past::stretch` and withhold it from `Past::ended`.

`Edits::correct` needs no model. It commits the new claim, then the verdict
and its link together. **Both claims can stand between those commits.**
After a crash, replay the same intent with a fresh clock after any lease
expires. The first receipt lets the engine finish without duplicating the
claim. Publish the stretch to background extraction only after success.
Refresh a rejected edit and keep its line out of extraction.

Withdrawing the correction removes the verdict. The earlier claim can
stand again if its own evidence survives. Forget its original lines to
remove it too.

## Limits

- Losing either original invalidates a jointly supported claim. A replacement
  link retains record numbers, the reason and positions for another
  comparison. It supplies no evidence. A redrawn predecessor and its
  surviving replacement remain unsettled until compared. Opening keeps the
  surviving request. Older verdicts without links cannot trigger this
  comparison. Historical reads omit pending marks whose onset is unknown.
- Opening prioritizes active standing requests by when they were said,
  falling back to when they were learned. Future requests follow active
  ones. Expired requests are excluded. Entries must fit whole. The host
  can read the cumulative `path_counts().opening_omitted` counter. The note
  includes `more_requests` when space permits.
- Notes spend at most a third of their time limit on embeddings. A late
  question vector removes only semantic matches from that note. Stored
  text left without a vector stays searchable by words until a later
  follow fills missing line and claim vectors in the durable view. Reopening
  resumes from missing rows. Notes never drain that backlog. The view binds
  each owner's vectors to a model name and dimension.
- A missed deadline or unverified source can prevent delivery. Extraction
  and comparisons depend on model answers. A receipt does not certify
  that an answer is true.
- The [withdrawal test](crash/erasure.rs) checks visible PostgreSQL rows
  and derived search columns after the follower catches up. Erased text
  can remain in WAL, old row versions before `VACUUM`, and backups.
  Physical erasure and backup retention are outside the engine.
