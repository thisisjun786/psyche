# Cognition engine (Moirai)

> [Record ownership](../../docs/development/modules.md#record-ownership)

Pure cognition logic owned by the `cognition-engine` product module. This crate has no dependency on `core`, `storage-engine`, `behavior-engine`, or `world-engine` (`contracts/module-graph.json`).

## Contents

- `src/ontology.rs`: read/projection/binding ontology verification and transition rules.
- `src/trust.rs`: deterministic trust ranking for contested memory lines (`Evidence`, `Verdict`, `rank`, `rank_group`).
- `src/recall.rs`: per-session recall deduplication, compaction tracking, and byte/character budget packing (`Sessions`, `Session`, `Search`, `Hit`, `QuotedItem`).

Database-backed interpretation and recall in `crates/cognition/src/memory/` and `crates/cognition/src/application/` still depend on the excluded core. Until the core builds, `autotests = false` and `autobenches = false` keep `tests/` and `benches/` out of the cognition crate. The core manifest and harness own them. The history and person grounding tests still need the missing `confirmation.sql` fixture.

## Closed conversations

Use `with_past` to read the host journal. `Past::ended` lists stretches by end
time. `Past::stretch` supplies original lines with message IDs and revisions,
including actions, actual settlements and the notes that were supplied.
Agent words and recalled notes can give context but cannot support a fact.
Each proposal names the lines it quotes. Before building a request, the
worker checks the stretch, lines and note sources together with `Commit::fallen`.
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
Other facts from the same record remain eligible.
Another session which saw the old fact receives one appended invalidation.
Each recall note names the contributing memory records and their sources.
An exhausted immediate write settles as `give_up` and returns an error.
Keep failure receipts so `done` can distinguish them from withdrawn memories.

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
the host's `Commit` and `Past` implementations. Without a reader the worker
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

Clone one `Recall` into the opening, heard and ended outlets. Opening returns
standing facts. Heard ignores common words and matches whole words or the
first two Hangul syllables. It omits facts already supplied.
Ended suggests looking for work after a session. Record the model-only notes
before sending them. On replay or when discarding a note, call `restore` with
the retained notes. The host checks their sources before each request and resets
the prefix on withdrawal. The worker cannot authorize an action.

## License

The source files here, and the files of `core` that [LICENSES/module-files.txt](../../LICENSES/module-files.txt) covers, are under the [LINA Module License 1.1](../../LICENSES/LINA-Module-1.1.txt): use as part of Psyche or LINA only, unless a separate written grant allows more.

## Verification

- `cargo test --locked -p psyche-cognition`
- `python3 scripts/ci/check_module_graph.py`
