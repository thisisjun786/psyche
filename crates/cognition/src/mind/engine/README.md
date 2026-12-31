<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Atropos in the cognition engine

> Atropos was called `Moirai`. Modules, commands and settings keep the old name until the [v1.1 rename](../../../../../docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names) lands.

`Engine` reads closed conversations and proposes records. The host owns the
original lines, permissions and model calls. The commit seat stores the
records and receipts. The search index can be rebuilt from the journal and
the surviving records.

A closed stretch usually takes one extraction request. The worker splits
long sessions at an estimated 16K input or output tokens and disables thinking
for extraction. It reserves space for a claim per new line, up to 256 lines
per request. A claim cites the line number and speaker in the submitted
batch. The worker resolves the original ID, revision and byte range locally.
It never schedules a verification call, including for old doubt receipts.
General assistant explanations stay searchable in the journal.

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

## Choose what extraction reads

Pass an `ExtractSourceFilter` to `Engine::with_extract_sources`:

- `All`, the default, shows every line in full.
- `PersonAndActions` shortens only the agent's own replies, to about 40
  tokens. It keeps the opening and the end word for word around `[…]`, so
  that an accepted offer still has something to refer to. The person, other
  speakers, session background and settled actions stay in full.
- `PersonOnly` shows only the person's lines. The model cannot cite another.
- `None` asks for no extraction and writes no receipt. A later change to
  another filter extracts the conversations that were waiting.

The filter changes the request alone. Lines keep their numbers, a claim cites
bytes of the original, and a step still depends on every line it settles, so
withdrawal and workspace isolation work as before. Indexing and recall read
the originals. A settled line is not read again after the filter changes.
`FromStr` reads the names `all`, `person_and_actions`, `person_only` and `none`.
What each filter does to recall and answers has not been measured.

## Leave behavior rules to the host

Atropos keeps evidence, facts, tastes and relationships. A person's standing
request about conduct (`always`) is also a behavior rule, which Lachesis scopes,
approves and withdraws. By default an opening shows these requests, because
nothing else may carry them into a new session. If the host gives such rules
to the model itself, call `Engine::with_host_rules`. Openings then leave every
standing request out. If the host keeps only some of them, call
`Engine::with_host_rules_for` and tell which messages it keeps. A request is still recorded, and recall can find it as evidence
when a question matches. Facts saved with `Remember` are not affected. They do
not record whether they are rules.

Psyche Core sets this while Lachesis keeps corrections (`PSYCHE_ADAPTATION`).
Lachesis then carries a lasting request into every later session of the same task,
and `Habits::keeps` names its message. Requests it does not keep stay in openings.
With corrections off, openings show standing requests as before.

## Link repeats and compare on demand

Register `period::Duplicate` to link repeated statements in code. It needs
the same holder, frame, audience and kind, a cosine similarity of at least
0.95 and no visible difference in names, numbers, dates, relations or
negation. Without vectors only identical text qualifies. The link cites
both claims. Withdrawing either one removes the link and leaves the other.

Register `period::Period` to have the model compare every new statement
with related ones while storing. This is optional and can take many calls.

Recall never asks a model and never writes. When it shows two standing
claims that look like different states of one thing, `Recall::contested`
names one pair. `Heard` passes it to `Engine::notice`. The worker offers
that single comparison once no extraction or thought is ready. A host that
can wait calls `notice` and then `adjudicate`. The verdict cites both
claims. A pair with any verdict, or whose comparison ran out of attempts,
is not offered again. The noticed pair lives in memory. After a restart
the next recall finds it again. Until then the note shows both statements
with their dates.

## Bring memories outside a conversation

`Engine::personal` returns the person's standing statements about themselves,
latest first, each with its record and the time from which it was known. It
returns only the personal layer, so nothing said about a project leaves its
workspace. It asks no model and marks nothing as delivered. The host bounds
the amount and checks each `source` again before use. Clotho's characters
receive their memories this way.

## Read a revision deadline

Use `recall::deadlines::Deadlines` with a synchronized view and the complete
set of dated claim IDs for one subject and deadline. The host supplies the
due date, revision selector and meaning of any missing span endpoints.
Keep the original claim IDs across corrections. Call `resolve` with the
revision, the instant in question and an optional knowledge cutoff.
A matching exception applies from its start up to, but excluding, its end.
Use `known()` for the date and `origins()` to explain the evidence.

Keep a `PendingReminder` per binding. Retry `release` with the current
inventory and impact after a correction, withdrawal or change in validity.
The host checks the exact action, reader and view mark inside its scheduling
transaction. Only a fresh, authorized, known date consumes the pending
reminder. The host owns durable scheduling and delivery.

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
withdrawal log before opening a restored view.

### Use a card in a conversation

In Psyche Core, selecting Atropos runs this worker
and its opening, heard and ended plugs. It rebuilds a memory view from
the seat and journal. Set `PSYCHE_MIND=off` to keep the short-fact worker.
Core uses `with_short_facts()` to keep the locations needed by remember and
correct available across sessions. Editable facts and invalidations take
priority within the shared note budget. Mind skips their delivered or
corrected source ranges during recall. A correction also retires claims
that cite any part of the corrected range and interpretations based on
those claims, including paraphrased requests at the start of a session.

The trusted launcher can additionally supply `PSYCHE_PEER_POLICY` as JSON.
This example authorizes one observation. A pattern needs at least one
more independent experience. Only the exact question `Tea?` in the
`chat` session is eligible for a reaction.

```json
{
  "owner": ["psyche", "local", "core"],
  "answers": {"chat": ["039a7de45a806263b24546690ebedd0f5ffab636ff906e84ba17bcc2e54689b3"]},
  "reactions": ["I like the aroma, too.", "Thank you for asking."],
  "sessions": {"past0": true},
  "experiences": [
    {"session":"past0", "seq":3, "revision":1, "id":17,
     "start":0, "end":24, "target":"person"}
  ]
}
```

In `answers`, map each conversational session to lowercase SHA-256
digests of the permitted UTF-8 prompts. Keep work requests out of this
list. Supply short, public phrases in the conversation language. The
private model may choose a phrase by number or abstain. It cannot write
text to the display.

Use the original journal sequence and revision, a stable event ID and
the half-open UTF-8 range containing the reason. Use `observer` for self.
A false session flag permits self-observation only. Reopen with an updated
policy after adding or removing witnesses. An optional `world_record` must
name a current Clotho meeting close witnessed by this agent. Only its
shared account accompanies the person's words. Atropos never writes back
to Clotho. Ordinary conversations work with World off.

Traits can be inferred independently. Set `PSYCHE_PEER_FEELINGS=on` to
also infer and use tastes, feelings and relationships for a product with
feelings enabled. `PSYCHE_FEELINGS=off` takes precedence. Their strength
falls linearly to zero over 30 days from the latest supporting experience.
Rebuilding an interpretation after withdrawal does not reset this clock.
The stored entry and confidence stay unchanged.

After a parent answer with no actions, `answer_cards` matches whole topics
in the latest placed question, up to four per perspective and 8 KiB total.
Only sessions supporting those entries go to the tool-free background
model. Its choice can add a phrase to the live text stream. No reaction enters
the final result, history, factual notes, child or permission requests.
If the sources change or the eight-second limit expires, omit the reaction.
Run `python3 crates/cognition/src/mind/engine/crash/peer_live.py target/debug/psyche`
after building both Core and the sibling worker to exercise this path.

## Rank with a dedicated judgment model

Bind `recall::TypedJudge` to one authenticated snapshot and pass it to
`with_judge`. It asks about relevance, grounding, premise conflict and
prompt injection separately. Relevance leads the order. Concrete evidence
and a contradicted premise raise a passage, and a suspected injection
lowers it. Nothing is removed, so only the note's size limit can leave out
a lowered passage. Sharing a speaker with the best match only breaks ties.
If any relevance answer is missing, the original order
stands. A missing answer on another axis adds no opinion. Read each answer
from `Ranked::advice`.

For an extracted claim, the grounding question includes the current words
around its citations. A claim without a citation, or with one that no
longer resolves, is never sent and ranks behind the other judged passages.

`TypedJudge::claim_advice` compares two claims that the ledger left
undecided. It returns nothing if a rule already settles the pair or a
citation is stale. It asks whether the cited words support each paraphrase,
and only then sends the comparison. The result never writes a verdict.
Live recall does not call it. A host calls it for the pair it wants to show
or review, with a query bound to the same snapshot.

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
- A note that runs past its time limit still returns the matches it already
  found, after the same withdrawal, retirement and correction checks. It is
  not marked as delivered, because the host may have stopped waiting. If the
  view could not catch up with the journal, the note stays empty.
- A missed deadline or unverified source can prevent delivery. Extraction
  and comparisons depend on model answers. A receipt does not certify
  that an answer is true.
- The [withdrawal test](crash/erasure.rs) checks visible PostgreSQL rows
  and derived search columns after the follower catches up. Erased text
  can remain in WAL, old row versions before `VACUUM`, and backups.
  Physical erasure and backup retention are outside the engine.
