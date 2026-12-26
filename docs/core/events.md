# Event stream (`events`)

> [Storage engine (Mnemosyne)](../../storage-engine/README.md) · [Core status](../development/not-running-yet.md)

The store keeps committed changes in `public.events`. [Migration 0037](../../storage-engine/postgres/migrations/0037_core_events.sql) created the append-only log as `memory.events` with an increasing `seq`, `source`, `kind`, `id` and `at`. [Migration 0206](../../storage-engine/postgres/migrations/0206_domain_schemas.sql) moved it to `public`.

## Transaction order

Writers serialize appends with the `public.events` transaction advisory lock. A transaction that also needs a row of `talk.conversations` takes the lock first, then the row. The inherited failure path is an exception. When a dispatched call has no stored result, `talk.settle_turn_calls` can add a session line and lock the row before the turn's event takes the advisory lock.

A forget takes `talk.forget_quoted_results`, the messages it names in ascending `message_id`, the events lock, then [the memory graph's lock](../store.md) and the remaining locks. Other transactions that need `talk.forget_quoted_results` also take it before the events lock.

## Talk message changes and out-of-window references

[Migration 0360](../../storage-engine/postgres/migrations/0360_talk_queued_edits.sql) defines `talk.messages_emit_event()`. For `talk.messages` with an `agent_id` and `source IN ('agent', 'core')`, the trigger appends `('talk', 'message', agent_id)` under the events lock when `content` changes, `forgotten_at` changes from `NULL` to non-`NULL`, or the row is deleted. This lets a reader refresh [message references](talk.md#turn-lifecycle-steering-compaction-and-crash-recovery) even when the changed message lies outside the current page.

## Sync cursor and resync

The original client protocol used an opaque `<boot>.<seq>` cursor. A new reader received an empty batch with the current cursor. A reader from the same boot could replay up to 500 missed events in `seq` order. An unknown boot, malformed cursor, larger gap or change of reader rights required a fresh snapshot (`{"cursor": "...", "resync": true}`). This is historical context for the sequence numbers. Psyche does not include that WebSocket server or its `ChangeMessage` contract.
