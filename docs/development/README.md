# Development

[Documentation map](../README.md) · [Contributor guide](../../AGENTS.md)

| Task | Reference |
| --- | --- |
| Find the component that owns a change | [Module names](modules.md) |
| Investigate a failure | [CI checks](ci.md) and [what does not run yet](not-running-yet.md) |
| Change the database | [Schema migrations](../store.md#migrations) and the [migration procedure](../../.agents/skills/store-migration/SKILL.md) |
| Understand a design choice | [Decision records](../decisions/README.md) |
| Plan a release | [Versioning](versioning.md) |

## Work on inherited code

Check the [module map](modules.md) and the nearest crate `README.md` before changing a shared interface.
The core is excluded from the workspace. Its historical tests and benchmarks
do not run as part of `cargo test --locked --workspace`.
