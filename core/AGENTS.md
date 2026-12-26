# Core sources

Psyche Core is planned. `core/` holds parts of the original server that it can build on. The [workspace](../Cargo.toml) excludes this package because it [does not build yet](../docs/development/not-running-yet.md). Read the [core docs](../docs/core/README.md) and the guide in the folder you edit.

## Structure

| Folder | Holds |
| --- | --- |
| [`src/memory/`](src/memory/AGENTS.md) | Memory storage, recall and refinement |
| `src/world/`, `src/permissions/` | Agent identity and permissions |
| [`src/talk/`](src/talk/AGENTS.md) | Conversation records and reply checks |
| `src/application/` | Work across domains: sessions and prompts, intake, evaluation, upkeep |
| [`src/adapters/`](src/adapters/AGENTS.md) | Agent tools and the engine protocol |
| [`src/platform/`](src/platform/AGENTS.md) | Models, assets, settings and crypto |
| `src/cli.rs` | Storage commands in `crates/storage/src/cli/` |
| [`tests/`](tests/AGENTS.md) | Integration tests and their harness |
| `crates/cognition/benches/` | Opt-in timings ([bench.md](../docs/core/bench.md)). No test run builds them. |

## Where to look

| Task | Path |
| --- | --- |
| Find what a short path such as `crate::model` means | The re-exports in `src/lib.rs` |
| Change `Store::scoped` or `Store::shared` | `crates/storage/src/store.rs`. `src/store.rs` only wraps it. |
| Change what is compiled in (migrations, workflow parts, scenarios) | `core/build.rs` |
| See which domain may use which | `ARROWS` in `scripts/ci/check_domain_boundaries.py` |

## Before you edit

- **One owner per record.** Only the owning domain reads or writes its schema, so ask that domain's code instead of querying its tables. `scripts/ci/check_domain_boundaries.py` holds this. Its allowlist is known debt: do not add a crossing to it to pass.
- **Agent scope.** Queries for one agent run inside `Store::scoped`. Goal and dispatch queries across agents run inside `Store::shared`, where row security hides private rows. An empty result can be this rule at work and not a bug.
- **Model calls are one question and one answer.** The core calls a chat model only through `core/src/platform/models/model/`, without tools or a loop. Work that needs either runs on the agent runtime. `scripts/ci/check_core_calls.py` holds this.
- **Pure memory logic** (ranking, recall budgets, relation rules) belongs in `crates/cognition/`. Core still compiles the database adapters from that folder.
- **Prompts** shared by LINA agents are files under `crates/behavior/base/`, compiled into the binary. The judge keeps its own under `core/src/platform/models/judge/prompts/`.
- **HTTP clients** come from `crate::http_client`. `clippy.toml` refuses the `reqwest` constructors, which panic without a TLS provider.
- **Schema changes.** For a table, column or stored function, follow the [store migration skill](../.agents/skills/store-migration/SKILL.md).
