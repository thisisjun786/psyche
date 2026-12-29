# World source inventory

Source names are relative to cad96c58e, before the move to `crates/world`. `server-core/` stands for the `src/` folder of the original server crate. The inherited sources were removed after their rules moved ([#34](https://github.com/thisisjun786/psyche/issues/34)).

| Source | Carry into the worker | Leave with its owner and why |
| --- | --- | --- |
| `world-engine/src/world/runner.rs` | Participant checks, fictional encounter and day rules, strict draft validation, observed references, and agent-specific views. Split the single call into numbered events and a close. | `run_cycle_for`, timers, random activity IDs and `WorldClient` give way to the host driver. Profile reads, locking and revision checks are core work. |
| `models.rs` | Step routes and effort choice | Product ledger labels and gateway settings stay outside. |
| `encounters.rs` | Directional peer effects and notes limited to participants | Friendship changes, shared work, heard accounts and posts are transactions. |
| `events.rs` | Fictional outcome, distinct observation provenance and revision-pinned evidence | Publishing, scoped reads and observation IDs require storage. |
| `character.rs`, `whereabouts.rs` | Caller-supplied character and presence at the proposed place and time | Fixed rules, mood caps, place adoption, corrections and evidence trails need identity and storage. |
| `switch.rs` | A late holder loses authority after a generation change | Only the seat changes generation or accepts a write. |
| `world-engine/tests/world_runner{,_live}.rs` | Scenarios for leakage, stale work, generation and replay | The inherited targets needed the original server and PostgreSQL. |
| `server-core/world/{agent,others,read,folders}.rs` | None | Identity, scoped reads and folder migration must work with simulation off. |
| `server-core/world/{assignments,responsibilities}.rs` | None | Even pure routing of work belongs to the product. Fiction cannot assign work. |
| `server-core/application/{friendships,context}.rs` | Preserve the distinction between witnessing, hearing and reading a post | Relationship writes and session context are external. Never regenerate a prompt slot. |
| `affection.rs`, `display_rule.rs`, `relationship_line.rs`, `tastes.rs`, `inner_*`, `self_refiner*` | None | Feelings, appraisals and extraction belong to cognition or product policy. `inner_deriver` calls inner judgment, not the meeting or day runner. |
| `services/mcp.rs`, `sessions/prompt.rs` | None | Tools, other-agent lists and session prompts stay with the host. |

The sources and adaptations are AGPL-3.0-only. See `docs/licenses.md` and decision 0009 in the repository.
