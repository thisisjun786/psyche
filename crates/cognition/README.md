# Cognition engine (Moirai)

> [Record ownership](../../docs/development/modules.md#record-ownership)

Pure cognition logic owned by the `cognition-engine` product module. This crate has no dependency on `core`, `storage-engine`, `behavior-engine`, or `world-engine` (`contracts/module-graph.json`).

## Contents

- `src/ontology.rs`: read/projection/binding ontology verification and transition rules.
- `src/trust.rs`: deterministic trust ranking for contested memory lines (`Evidence`, `Verdict`, `rank`, `rank_group`).
- `src/recall.rs`: per-session recall deduplication, compaction tracking, and byte/character budget packing (`Sessions`, `Session`, `Search`, `Hit`, `QuotedItem`).

Database-backed interpretation and recall in `crates/cognition/src/memory/` and `crates/cognition/src/application/` still depend on the excluded core. The CI crate keeps its original module list. Until the core builds, `autotests = false` and `autobenches = false` keep `tests/` and `benches/` out of the cognition crate. The core manifest and harness own them. The history and person grounding tests still need the missing `confirmation.sql` fixture.

## License

The source files here, and the files of `core` that [LICENSES/module-files.txt](../../LICENSES/module-files.txt) covers, are under the [LINA Module License 1.1](../../LICENSES/LINA-Module-1.1.txt): use as part of Psyche or LINA only, unless a separate written grant allows more.

## Verification

- `cargo test --locked -p psyche-cognition`
- `python3 scripts/ci/check_module_graph.py`
