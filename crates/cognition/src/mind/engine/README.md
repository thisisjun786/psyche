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

The prompt asks for this, and the worker checks it in every answer. A
statement about the person that cites the agent's own line is dropped as
`PersonFromReply`. A fact, a relayed report or an event from such a line is
dropped as `GeneralReply`, unless it names work the agent did or promised or
the person's next line accepts it. A fact or an event also stays if the agent
ran more than a lookup in the same turn and it tells more than what was said. The receipt lists what was dropped. Statements about the person
that an earlier version drew from the agent's words stay in the seat, and
recall and openings leave them out.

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

- `WithoutLookups`, the default, shows every line in full except what a tool
  merely looked up: `find`, `grep`, `ls`, `read`, `look_back`, and a `shell`
  command in which every program only prints. Any other tool shows one line: what
  it was asked to do and what came of it, such as
  `cargo test → test result: ok. 12 passed`.
- `All` shows every line in full.
- `PersonAndActions` leaves out the same as `WithoutLookups` and shortens the
  agent's own replies to about 40 tokens. It keeps the opening and the end word for word around `[…]`, so
  that an accepted offer still has something to refer to. The person, other
  speakers, session background and settled actions stay in full.
- `PersonOnly` shows only the person's lines. The model cannot cite another.
- `None` asks for no extraction and writes no receipt. A later change to
  another filter extracts the conversations that were waiting.

The filter changes the request alone. Lines keep their numbers, a claim cites
bytes of the original, and a step still depends on every line it settles, so
withdrawal and workspace isolation work as before. Indexing and recall read
the originals. A settled line is not read again after the filter changes.
`FromStr` reads the names `without_lookups`, `all`, `person_and_actions`, `person_only` and `none`.
What each filter does to recall and answers has not been measured.

Whatever the filter, recall and openings leave out statements that an earlier
version drew from a lookup. Their records stay. A result that the current
conversation still shows does not return as a statement either.

The first request for a run also shows up to two lines right before it, from the
run before it in the same conversation, as `context_only`. They explain a reply
such as "do that" and cannot be cited. None is shown across a compaction or after
its withdrawal. The fixed instructions and the schema are the same bytes for
every request, and what differs, such as `limit`, is part of the input.

A search by meaning drops hits below `Embed::floor` of the model that embedded
the question, so that a greeting does not recall the nearest of everything. A
model without a measured floor drops none. A reranker drops what it scores at or
below `Judge::floor`. Recall also offers it other words of the speaker it found.
They stay only if they score closer to the best match than to that floor.

## Keep withdrawn rules out

Atropos keeps memory only: facts, events, exact words, what people like and
the history between them, each with its sources and dates. How the agent
behaves, feels or presents itself belongs to Lachesis. When a person asks for
a way of working, Atropos records that they asked for it, as a plain fact.
An opening never volunteers such a request, and recall finds it as evidence
when a question matches. Lachesis scopes, approves and withdraws the rule.

A withdrawn rule must not come back as a memory. Tell the engine which
messages hold one:

```rust
let engine = engine.with_withdrawn(move |line| rules.withdrew(line));
```

The engine then leaves out the message, every claim that cites it and
everything derived from those claims. This covers the opening, the note after
a cut, live recall with its neighboring lines, `Engine::personal`,
`Engine::recurring_tastes` and peer cards. It asks again for each note, so a
rule withdrawn between two messages is gone from the next one. Other memories
are unaffected. A claim that the withdrawn message had replaced stands again.
The originals stay in the journal, and a direct search through `recall_view`
still finds them. `moirai::Recall::with_withdrawn` does the same for a host
that uses the short facts without this engine.

Psyche Core passes `Habits::withdrew` while Lachesis keeps corrections
(`PSYCHE_ADAPTATION`).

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

## Reflect once the conversation rests

`thought::reflections()` lists what is built on settled statements, in order:
`Concept` links names, `Reading` keeps a tentative impression and `Page`
writes the account of a subject. `Concept` settles a typed alias and a plain
"Mina is also known as Mimi" in code and asks a model only about a doubtful
pair. `mind-cli` registers the same list.

Psyche Core runs them in that order once ten minutes passed since the last
exchange in the journal, whichever process had it. A command that ended
early leaves them to the next one. A backlog is worked off without a limit on
requests, and a new exchange pauses it until the next rest. `Period` stays off.

Pass the name that the person goes by to `Engine::with_person_label`. Psyche
Core takes it from Lachesis ("Call me Mira") when a session opens.
New lines and statements carry it, and statements stored before it are read
under it. The name never changes who owns a record.

## Bring memories outside a conversation

`Engine::personal` returns the person's standing statements about themselves,
latest first, each with its record and the time from which it was known. It
returns only the personal layer, so nothing said about a project leaves its
workspace. It asks no model and marks nothing as delivered. The host bounds
the amount and checks each `source` again before use. Clotho's characters
receive their memories this way.

`Engine::recurring_tastes` returns what the person said they like or prefer on
at least two separate original lines, or more if the host asks. It counts
statements linked as repeats together, and never a copy or a relay of a line.
A taste that the person took back starts at zero again. Each `Recurring` holds
the latest wording and the original lines behind it. Tastes that a peer card
concluded from enough lines are included. Atropos only reports them. Whether
the agent picks one up is for Lachesis to decide.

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

A tutor and a writing assistant can use the same worker. It concludes what
the agent knows about the person, as a `Trait` (a lasting quality or habit) or
a `Taste` (what they like or dislike). The host binds
`peer::Dreamer::new(owner, now)` to a background pass with `with_dreamer`.
Supply the allowed original sessions and the exact line revisions of
witnessed experiences. Each needs a stable event ID across retellings and the
UTF-8 byte range that gives the reason. Only authorize direct person lines
with that evidence. Unknown origins, visit counters and copies cannot
establish independent experiences. Keep IDs opaque and stable. Omit the
policy to disable both reasoning and cards.

`peer::Dreamer::every(owner)` needs no list. Every direct line of the person,
in any session, is then one experience and its own reason. Two statements from
one line count once, and so do lines that repeat each other.

After extraction, drive the same worker and past writer. Allow the
`mind_deduction` and `mind_peer` record kinds in the host. One private
request draws an observation from one verified passage. A second infers
a pattern from the latest 2 to 32 independent observations on the same
topic and facet. Each step has its own receipt. An invalid answer
leaves the previous stage intact. Raise `retry` on a later pass after
the driver exhausts its attempts. A successful empty answer settles
that input. Fresh evidence changes the induction key.

An opening, and the note after a shortened conversation, begins with the card
in at most 1,500 characters. Tastes and traits that rest on an event marked
fiction stay out. A later message does not repeat it.

Call `peer_cards` with the authenticated owner, host-selected audience and
knowledge cutoff. Only the answer audience receives a card. Keep these
interpretations out of search, instructions, work and permission decisions.
Recheck the seat records and source revisions before dispatch. An edit
supersedes prior evidence for the affected topic. Removing a session
invalidates entries that depended on it and permits fresh induction from
survivors. Restore the seat and its withdrawal log before opening a restored
view.

Earlier versions also stored feelings, the relationship and observations of
the agent itself in these two record kinds. They stay in the seat, and every
reader passes over them.

### Run it in Psyche Core

In Psyche Core, selecting Atropos runs this worker
and its opening, heard and ended plugs. It rebuilds a memory view from
the seat and journal. Set `PSYCHE_MIND=off` to keep the short-fact worker.
Core uses `with_short_facts()` to keep the locations needed by remember and
correct available across sessions. Editable facts and invalidations take
priority within the shared note budget. Mind skips their delivered or
corrected source ranges during recall. A correction also retires claims
that cite any part of the corrected range and interpretations based on
those claims.

Core builds the card by itself, with `Dreamer::every`. This adds up to one
background call for each thing remembered about the person, and one more when a
topic has new evidence. The trusted launcher can supply `PSYCHE_PEER_POLICY` as
JSON to replace that with its own list. Empty `sessions` and `experiences` turn
the card off.
This example authorizes one observation. A pattern needs at least one
more independent experience.

```json
{
  "owner": ["psyche", "local", "core"],
  "sessions": {"past0": true},
  "experiences": [
    {"session":"past0", "seq":3, "revision":1, "id":17,
     "start":0, "end":24, "target":"person"}
  ]
}
```

Use the original journal sequence and revision, a stable event ID and
the half-open UTF-8 range containing the reason. `target` can only be
`person`. A session marked `false` or left out supports nothing. Reopen with
an updated policy after adding or removing witnesses. An optional
`world_record` must name a current Clotho meeting close witnessed by this
agent. Only its shared account accompanies the person's words, marked as
fiction in the request and in every conclusion that rests on it. Atropos never
writes back to Clotho. Ordinary conversations work with World off.

## Rank with a dedicated judgment model

Bind `recall::TypedJudge` to one authenticated snapshot and pass it to
`with_judge`. It asks about relevance, grounding, premise conflict and
prompt injection separately. Relevance leads the order. Concrete evidence
and a contradicted premise raise a passage, and a suspected injection
lowers it. A passage is left out only if the judge is sure that it is not
relevant and no sure answer calls it evidence or a contradiction. A fact on a
line that leads to an answer stays while any other fact of that line does. If
every passage of a full window is left out, those ranked behind it go as well.
Every other passage only competes for the note's size limit. Sharing a speaker with the best match only breaks ties.
If any relevance answer is missing, the original order
stands, without the passages that are left out. A missing answer on another axis adds no opinion. Read each answer
from `Ranked::advice`.

For an extracted claim, the grounding question includes the current words
around its citations. A claim without a citation, or with one that no
longer resolves, is never sent and ranks behind the other judged passages.

A judge with little room can score only the first passages it gets. The others keep their order
behind them. `recall::axes` and `RecallScore::of` give such a judge the same four questions.

`TypedJudge::claim_advice` compares two claims that the ledger left
undecided. It returns nothing if a rule already settles the pair or a
citation is stale. It asks whether the cited words support each paraphrase,
and only then sends the comparison. The result never writes a verdict.
Live recall does not call it. A host calls it for the pair it wants to show
or review, with a query bound to the same snapshot.

## Search by meaning without the main model

`Engine::with_shadow` adds a model that runs on this computer. `follow` keeps a
second index for it in the same view, beside the main one and with its own gaps,
which `Followed::missing_shadow` counts. A question goes to both models at once. If
the main one answers, only its index is searched. If it fails, is late, has another
space than the view, or is not set, only the shadow is. The two never rank
together. `Engine::path_counts().shadow_searches` counts the questions that the
shadow answered. Withdrawing a memory removes it from both indexes in one step.

## Recover from an embedding model change

`Heard` and `Opening` still index new text when the configured model name
or dimension differs, or the view contains vectors of unknown origin.
Neither plug asks that model for a vector in that case. Word, time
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
  surviving replacement remain unsettled until compared. Older verdicts without links cannot trigger this
  comparison. Historical reads omit pending marks whose onset is unknown.
- An opening shows impressions of the person, then what changed since the last
  conversation. Entries must fit whole, and what does not fit waits for a
  question.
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
