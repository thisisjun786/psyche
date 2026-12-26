# Talk

This folder holds conversation records and reply checks used by memory and the core. The product owns the conversation loop. See the [core guide](../../AGENTS.md) for build status and the [engine page](../../../docs/core/engine.md) for frames.

## Where to look

| Task | Path |
| --- | --- |
| Read conversation records for memory | `records.rs` |
| Separate the person's words from attachments and fetched pages | `said.rs` |
| Find stored session lines | `kept.rs`, `lines.rs` |
| Split a streamed reply into messages | `split.rs` |
| Hold a reply until a check passes | `presend.rs`, `bond_guard.rs` |
| Review subagent limits | `subagent.rs` |
| Map a turn failure to a client-visible cause | `failure.rs` |

## Conventions

- Read the person's own words through `said.rs`. The stored text may also hold attached files, fetched pages and the question of a card.
- Hold the entire reply during a pre-send check, including history, notices and session lines. See `core/tests/presend_check.rs` and `core/tests/bond_guard.rs`.
- Keep the tools in `subagent.rs` read-only. `core/tests/talk/subagent_rules.rs` covers the refusals.
- Discard provider error text because it can repeat the request. Keep only the status, size and the core's own reason.
