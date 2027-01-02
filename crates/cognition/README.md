# Cognition engine (Atropos)

> Atropos was called `Moirai`. Modules, commands and settings keep the old name until the [v1.1 rename](../../docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names) lands.

> [Record ownership](../../docs/development/modules.md#record-ownership)

`psys-cognition` implements Atropos. It uses the shared types and Outlets and runs independently of Psyche Core, Mnemosyne, Lachesis and Clotho.

## Contents

- `src/ontology.rs`: read/projection/binding ontology verification and transition rules.

## Closed conversations

Use `with_past` to read the host journal. `Past::ended` lists stretches by end
time. `Past::stretch` supplies original lines with message IDs and revisions,
including actions, actual settlements and the notes that were supplied.
Agent words and recalled notes can give context but cannot support a fact.
A participant with the name of the agent stays somebody else (`Said::other`).
Each proposal names the lines it quotes. Before building a request, the
worker checks the stretch, lines and note sources together with `RecordReader::fallen`.
This also covers an original journal that still contains words forgotten in
a damaged fork. Unknown external sources stand. An unavailable seat defers
the request. If no lines survive, an empty result advances the stretch.
The claim guards the stretch and all exposed sources until commit. Only
quoted lines remain dependencies of the settled facts.

Shortening keeps the original claim and its full basis. The driver and
private host must await the source check before sending a shortened
request. A pending check never counts as a failed shortening. Withdrawal
invalidates the claim even if it happens after dispatch.

The host can also offer `Remember` as an outward tool during a session.
Pass the original person line to `keep` or `replace`. For `replace`, select
the old fact with `FactPlace::from_fact(record, fact)` using the note's record
number and the corresponding fact. `start` and `end` are UTF-8 byte offsets
in the original line, with `end` excluded. Wait for settlement
before acknowledging it. Compute the key without a seat using
`Remember::keep_key(line, quote)` or `Remember::replace_key(&old, line, quote)`.
After a crash, pass that key to `done` with the same owner, even if the
write never returned. Only `replace` checks the old record's visibility.
The next recall can use the new fact without waiting for the session to end.
Background extraction drops overlapping quotes. A replacement receipt
names the old line and byte range and the new line. Overlapping quotes stay
excluded from recall and extraction even after the replacement is forgotten.
Other facts from the same record remain eligible. Statements that the background
drew from the corrected sentence fall only if they say what was corrected, or if
that cannot be told.
Another session which saw the old fact receives one appended invalidation.
Each recall note names the contributing memory records and their sources.
An exhausted immediate write settles as `give_up` and returns an error.
Keep failure receipts so `done` can distinguish them from withdrawn memories.

`Engine::with_pause` reads several short runs of one conversation in one extraction
of up to about 16K tokens. While the conversation is open, its last runs wait
until it has been quiet for the given time, until they fill a request or
until a later run shows that a summary replaced them. `Worker::wake_at` names
the time. Until then recall finds their words as they were said. Each memory still rests
on its own line and run, so forgetting one turn leaves the others alone.

For a background correction, verification commits a `selection` containing
the old ranges and approved draft positions without the words. If the new
line is withdrawn before verification commits, the draft ceases to stand.
After approval, withdrawing the correcting words removes those words but
does not restore the error. Each selection publishes the verified facts
under its own `publish` key derived from the verification step. The key
includes the stretch revision and any shortened range. The draft and
selection must still stand at commit. Only the quoted sources remain
dependencies of the memory. The following `replace` steps carry no words.
An earlier correction of the same range cannot prevent publication.
If the draft is gone, only the replacement receipts are needed.

Construct `moirai::Moirai::new(seat, model, effort).with_past(past)` using
a read-only `RecordReader` over the host's seat and its `Past`. The driver
commits what the worker proposes. Without a `Past` reader the worker
cannot select new conversations. Tests supply a scripted reader.

The host drives the worker after a conversation or during idle time. It claims
each step before asking the model. The worker selects the oldest live source
without a completed draw. A nonempty draft gets a separate verification step.
An empty result settles the source too. A new revision requires fresh
verification even for verbatim statements. The host checks the claim and source
revision again when it writes. Completed keys survive withdrawal and restart.
If one stretch cannot be read, the worker tries later stretches and reports
the error when no other work remains. A shortened draw records the unread
line IDs. The next draw for that range names its first and last line in the
key. Giving up the shortened part also records the unread prefix. A shortened
check retains every line cited by the draft. A duplicate line ID settles the
malformed stretch as `give_up` so the next conversation can proceed.

The choice of **how to draw a result remains open**. `moirai::drawing` owns the
private request, its shape, shortening and the checks that produce one proposal.
Today it asks for a structured answer and checks each quote against the messages
actually sent. Verification can only select from the draft. A test substitutes
two scripted calls and runs the same crash and competing-worker cases. Neither
strategy opens a session. The step keys, receipts and recall format stay fixed.

Clone one `Recall` into the opening, heard, shortening and ended Outlets.
Shortening chooses the standing facts again for a history that is cut. Opening returns
standing facts, the newest six within the size limit. Everything saved with
`remember` is standing, so many later facts can push out an older one.
Heard ignores common words and matches whole words. A Korean word matches
whatever particle or verb ending follows it, and never another word that only
begins like it. It omits facts already supplied.
Ended suggests looking for work after a session. Record the model-only notes
before sending them. On replay or when discarding a note, call `restore` with
the retained notes. The host checks their sources before each request and resets
the prefix on withdrawal. The worker cannot authorize an action.

## Deleted lines

A host deletes a message in its journal without telling the memory. Before a
note quotes anything, the engine and `Recall` ask `Past::gone` about all of its
sources in one lookup and leave out every line that was deleted or
replaced. Pass the conversations to `Recall::with_past` if it runs without the engine. The next
follow then takes the line out of the view.

A memory in its own words would still stand. A host that wants it gone with the line
calls [`mind::deleted::withdraw_deleted`](src/mind/deleted.rs) after the deletion. It
withdraws every record that rests on a deleted line and leaves other engines alone.

## The directory of people

[`mind::directory`](src/mind/directory.rs) keeps which accounts are one person, team,
organization or other group. Two accounts are never joined by code. `propose`
records a link with its reason, `confirm` is for the owner alone, and `decline`
settles it. Whoever concludes something from two accounts being one names
`Book::basis` in `made_from`. `split` takes them apart and withdraws those
conclusions, and the ones that rest on sources of an account from each side.
What rests on one side stays. The entries are ledger records under the engine name
`directory`, so a backup holds them and no rebuilt view can lose them.

## Personal and workspace memory

One owner has one ledger and two layers in it. `claim::Layer::Personal` holds
what the person told about themselves and follows them everywhere. Everything
else is `Layer::Workspace`, the default, and is recalled only where it was said.
Pass `workspace::WorkspaceScope` to `Engine::with_workspace` (or to
`moirai::Recall::with_workspace` without the engine) to turn this on. Without
it requests, recall and ranking are unchanged.

- `Workspace::folder` names a workspace by its canonical folder and
  `Workspace::from_id` by any identity the host already made canonical.
- The host implements `Workspaces::of`, which names the workspace of each
  original line from its own records. The model never supplies it.
- Extraction may mark a person's own statement as personal. Hearsay, fiction
  and the agent's words cannot be. `Remember::in_layer` saves a layer chosen by
  the host, and a correction keeps the layer of what it corrects.
- An unlabeled statement or an unknown origin stays hidden elsewhere. A page or
  reading needs every statement below it to be readable, so one that mixes
  workspaces is withheld.
- Elsewhere a personal statement brings only its own words, never the rest of
  the line or the turns around it.
- Peer cards are read in every workspace, so only personal statements shape them.
- Nothing is copied between layers. Forgetting a line removes it everywhere.

## Words from outside a conversation

`mind::external::Originals` keeps what a file or a page says. The core hands over sentences that
code found in the original, and each claim is made from that original, whatever summary led to it.
It is kept as what the source says, never as what the person said, and a recall names the address.
When a version replaces a sentence, the old one keeps the time it held, so a question about the past still
finds it. Withdrawing the original removes all of its claims. Wrap the host's `Past` in
`WithOriginals` so that evidence can be read back.

### What arrives in the stores of originals

`mind::external::arrivals::Arrivals` learns from a `Shelf`, a store of originals that can only be
read: messages that were read in, or what was on a screen or heard. As with documents, a model
points at sentences and code finds them in the text.

- Several short originals go into one request. After a request a few words wait 15 minutes, so that
  more can come along.
- Each memory has the `OriginalRef` that it came from in `made_from`. A newer version of a message,
  or its deletion at the source, ends what it no longer says and costs no request if nothing is new.
- Deleting an original ends no memory. Withdrawing one does, and it is not read again.

`mind::external::trace` goes the other way: from a memory back to the originals in `session`,
`ingest` and `capture` that it was made from.

### Whose words they are

Before a sentence is kept, `Originals` looks at the kind of its source, who wrote it, whether it is about
real life, and its version (`Provenance`). An address alone makes no source.

- What a space supposes or tells is never promoted, and neither is a record of another engine.
- What an agent wrote is not learned as if it came from outside. A host that knows which sentences
  an agent wrote into a document, a message or a screen names them through `OwnWords`, and they are left out.
  The sentences of people beside them are quoted as before.
- A document that an agent published in a library of versions is learned, and each memory names the agent that wrote it.

### Long documents in versions

`mind::external::documents::Documents` learns from documents that somebody keeps in versions, such as research
in Git. The host implements `Library`, which lists versions after a number and opens the text of one. It has no way to
write. `Documents` is no worker of its own: the host's worker calls `settle` before and `next` after the engine's own
work, and hands it the steps that it `owns`.

- Every version is read once, in order. So each memory names the version that said it, and an older one stays as history.
- A long text goes out in parts of 24 KB, up to 384 KB. Parts that the version before already had are not sent again.
- The model only points at sentences. Code keeps those that the text really has. Line breaks do not count.
- A deleted document ends what it said and costs no request.
- Withdrawing one version or the whole document removes what came from it, and it is not read again.

## What a recalled note shows

`mind::recall` ranks memories first. Rank and space decide what a note holds,
and the note then lists its entries from oldest to newest with their dates.

- `Query::chars` bounds the whole note. It defaults to `Heard::MAX_CHARS`,
  about 8,000 tokens. `Engine::with_recall_limits` lowers it for a live host, and
  `Engine::with_heard_chars` only for messages of a running conversation, which add
  at most 6,000 characters unless a host chooses. Small talk such as "How's it
  going today?" brings three short entries at most.
- Tool results are neither search results nor context. A fact drawn from one
  stays and still names it in `Note.from`.
- One copy of what was said is enough. A statement and the original it was drawn
  from never stand side by side. The original stands if only it mentions a part
  of the question, or if it is about as short and leaves no part out. The person's
  own words also stand where they rank first. Otherwise the statement does. If the
  original had to be shortened and lost what the statement says, both stay. A change
  or a dispute is always shown as statements.
- A greeting, a goodbye or a command such as `/exit` asks for nothing, so it
  brings no note along. The live note leaves such lines out too. A direct
  search still finds them.
- A live note follows the breadth of the question: 8 entries and 2 more for each
  part of it, up to 24, and 24 for a list, a count or a period. At most a third
  only explain another entry. Each reply of the agent takes up to 400
  characters, except the one a question asks about. `Limits::items` and
  `Limits::reply_chars` set other numbers.
- `Query::once`, which the live plug sets, tells each thing once while its note
  is in the conversation. `moirai_ranges` then also names the records whose
  statements the note shows, so a host that restores the retained notes needs
  no other state. A changed memory is a new record and is told again.
- `Limits` divides that space. The first three long originals may use 3,000
  characters, lines confirmed as the person's own 1,500 and others 600. Space
  that nothing else needs goes back to the shortened ones.
- When the question asks for a sequence, a count or a list, the agent's own
  replies start at half a preview, so what the person said in other
  conversations gets its turn first. A question about what the agent said
  keeps the usual shares, and its best matching reply may use 3,000 characters
  whatever its rank, once the matches above it have room for a preview. A long
  reply right after a matching request by the person ranks with that request.
- A shortened original keeps its opening and the sentences closest to the
  question. `[…]` marks each cut and the entry has `"shortened": true`. Only
  the shown byte ranges count as delivered, so a later note can bring the rest. With
  `Query::once` a long rest returns only for a word of the question that the
  shown part lacks.
- The best matches of up to five conversations also show two turns before and
  after each match, within 12,000 characters and three eighths of the note.
  Zero in any `zoom_*` field switches this off.

Those turns come through the same `View` as every other line and are named in
`Note.from`. A turn that was forgotten, restricted, superseded, already visible
or outside the period in question is left out. If the seat reports a withdrawal
that the view has not seen, no turn is added on its account and the final check
still refuses a note that rests on it.

## License

Atropos is [AGPL-3.0-only](../../LICENSE).

## Verification

- `cargo test --locked -p psys-cognition`
- `python3 scripts/ci/check_module_graph.py`
