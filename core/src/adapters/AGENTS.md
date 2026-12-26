# Adapters

`tools/` holds tools the core runs for an agent and `wire/` speaks to the engine. See [core/AGENTS.md](../../AGENTS.md) for build status and shared rules.

## Where to look

| Task | Path |
| --- | --- |
| Add or change an agent's tool | One file in `tools/`, registered in `tools.rs` |
| Change how a large tool result is cut | `tools/budget.rs` |
| Add or change an engine frame | `wire/frame.rs`, then `agent-runtime/lina/frames.ts` and `docs/core/engine.md` |
| Change how the engine starts, stops or is read | `wire/pump.rs` |
| Change which MCP servers a turn gets | `wire/servers.rs` |
| Change file or network limits of a process on Linux | `wire/landlock.rs` |

## Conventions

### Tools

- `Tools::host` decides which tools a conversation gets and which a goal session gets. Add the module to the right `reg!` list.
- A tool counts as mutating unless `read_only` or `mutating_by` says otherwise. Recovery after a crash relies on this.
- Tools that must be loaded from the start are listed in `ToolPackage::load_mode` in `wire/frame.rs`. The rest are found by search.

### Wire

- `wire/frame.rs` and `wire/session.rs` are pure: no I/O and no clock. Processes and pipes belong in `wire/pump.rs`.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Query another domain's tables here | `scripts/ci/check_domain_boundaries.py` counts it. The entries for this folder in `.github/domain-boundary-allowlist.txt` are known debt. |
| Change a frame on one side only | `scripts/ci/check_frame_drift.py` compares the Rust and TypeScript types. |
| Make a network call inside a transaction | If the transaction holds `events::LOCK`, every other event writer waits. |

## Commands

From the repository root:

```sh
python3 scripts/ci/check_frame_drift.py
```
