# World engine (Cradle)

Cradle is [MIT licensed](../../LICENSE). The [licence policy](../../docs/licenses.md#licence-policy) lists the engine files that remain in the core.

`src/world/` holds character, encounters,
events, model choices, the runner, the World switch and whereabouts.
Agent identity and work assignments stay in [`core/src/world/`](../../core/src/world/).

The module list in `core/src/world.rs` still exposes these files as `crate::world`.
The runner tests in `tests/` use the core's shared harness. Cradle has no separate
Cargo package yet. The core is outside the workspace, so these files do not run
in CI. See [what does not run yet](../../docs/development/not-running-yet.md#cradle).

The world engine will advance the simulated world and propose shared events. If two agents meet in a cafe, the world engine describes the meeting. The cognition engine decides what it means to each agent.

The core checks and commits the event. An event in World grants no real-world permission. Turning World off leaves identity, permissions and work available.

[How the engines share responsibility](../../docs/decisions/0034-psyche-proposes-core-commits.md)
