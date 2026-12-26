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
Each proposal names the lines it quotes. The claim names the stretch.

The host can also offer `Remember` as an outward tool during a session.
Pass the original person line to `keep` or `replace`. Wait for settlement
before acknowledging it. After a crash, check the exact key with `done`.
The next recall can use the new fact without waiting for the session to end.
Background extraction drops overlapping quotes. A replacement receipt
continues to hide the old record even if the replacement is later forgotten.
Another session which saw the old fact receives one appended invalidation.

Construct `moirai::Moirai::new(seat, model, effort).with_past(past)` using
the host's `Commit` and `Past` implementations. Without a reader the worker
cannot select new conversations. Tests supply a scripted reader.

The host drives the worker after a conversation or during idle time. It claims
each step before asking the model. The worker selects the oldest live source
without a completed draw. A nonempty draft gets a separate verification step.
An empty result settles the source too. If withdrawing a line hid a verified
record, a new revision can restore whole surviving person statements verbatim
in one step. Paraphrases still need verification. The host checks the claim and source
revision again when it writes. Completed keys survive withdrawal and restart.

The choice of **how to draw a result remains open**. `moirai::drawing` owns the
private request, its shape, shortening and the checks that produce one proposal.
Today it asks for a structured answer and checks each quote against the messages
actually sent. Verification can only select from the draft. A test substitutes
two scripted calls and runs the same crash and competing-worker cases. Neither
strategy opens a session. The step keys, receipts and recall format stay fixed.

Clone one `Recall` into the opening, heard and ended outlets. Opening returns
standing facts. Heard matches whole words and omits facts already supplied.
Ended suggests looking for work after a session. Record the model-only notes
before sending them. On replay or when discarding a note, call `restore` with
the retained notes. The host checks their sources before each request and resets
the prefix on withdrawal. The worker cannot authorize an action.

## License

The source files here, and the files of `core` that [LICENSES/module-files.txt](../../LICENSES/module-files.txt) covers, are under the [LINA Module License 1.1](../../LICENSES/LINA-Module-1.1.txt): use as part of Psyche or LINA only, unless a separate written grant allows more.

## Verification

- `cargo test --locked -p psyche-cognition`
- `python3 scripts/ci/check_module_graph.py`
