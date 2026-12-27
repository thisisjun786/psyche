# Core tests

These integration tests belong to the [excluded core package](../AGENTS.md). They do not build or run in this workspace yet. See [what does not run yet](../../docs/development/not-running-yet.md) for the missing dependencies.

## Structure

| Folder | Holds |
| --- | --- |
| `support/` | The throwaway Postgres store, one database for each test, and shared helpers |
| `server/` | Server harness with a test home and a mock gateway |
| `fixtures/` | Test data, the stand-in engine and the stand-in MCP server |
| `memory_suite/` | Memory, forgetting and migrations |
| `crates/storage/tests/memory_suite/` | Storage and restore cases |
| `store_rules/` | What migrations leave: row security, grants, constraints and triggers |
| `engine_local/` | Turns and the engine protocol on the stand-in engine |
| `talk/` | Conversation turns on the real engine, run by `engine_talk.rs` |

## Where to look

| Task | Path |
| --- | --- |
| Test a migration | `store_rules/`, `memory_suite/migrate.rs` |
| Review correction replay cases | [Fixture format](../../crates/cognition/tests/fixtures/correction_replay/README.md) |
| Script the model's replies | [crates/mock-gateway/README.md](../../crates/mock-gateway/README.md) |
| Test an engine frame | `engine_local/wire.rs` with `fixtures/engine_stand_in.rs` |

## Conventions

- **Add to a suite** instead of adding a binary, since each binary links the crate again and starts its own store when it needs one. Declare the module in the suite's root file or in its parent module. See `core/build.rs` for automatic collection in `talk/`.
- **Database.** Call `support::database(name)` for a migrated, empty database. It is dropped with the value.
- **Engine-only cases** in a default target carry `#[cfg(feature = "engine")]`. `core/Cargo.toml` lists targets that require a feature.
- **Live targets** (feature `real-model`) call a paid model. Run them only on purpose.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Mark a test `#[ignore]` | `scripts/ci/check_anti_slop.py` flags it. |
| Leave a new file undeclared | It is never compiled, and nothing reports it. |
| Use real names, conversations or credentials in fixtures | The repository is public. Existing sets hold invented cases. |
