# Core components

[Module names](../development/modules.md#core-and-terminal) · [What a core commits](../decisions/0034-psyche-proposes-core-commits.md) · [Product boundary](../decisions/0035-lina-is-built-on-psyche.md)

**Psyche Core is planned.** [`core/`](../../core/) contains components inherited from LINA. The package is [excluded from the workspace](../development/not-running-yet.md) and has no runnable server here. The names `lina-core`, `lina_app` and `LINA_*` still occur in package metadata, database roles and runtime interfaces.

## Storage

[`Store::scoped`](../../storage-engine/src/store.rs) sets `lina.agent_id` for an agent's transaction. In `Store::shared`, PostgreSQL row-level security hides agent-private rows. See [store ownership](../store.md) and the [SQL migrations](../../storage-engine/postgres/migrations/).

[Mnemosyne](../../storage-engine/README.md) holds PostgreSQL storage, large files, backups and recovery. The [storage notes](storage.md) describe the inherited layout and backup procedures. The [runtime session files](engine.md#process-isolation-and-lina-entry) are separate from the lines the core stores for replay.

## Owner-client gate

The host decides which clients may authorize sensitive changes. In the inherited design, a paired token identifies a client, while an owner-only write also requires an admitted owner device. A failed device lookup leaves the action closed. A proxy's forwarded address is trustworthy only when the host can verify the proxy. [Approvals](permissions.md#the-passkey-check-on-approvals) may also require a passkey. [MCP remote sign-in](mcp.md#remote-sign-in) binds the flow to the device that started it.

## Shared core platform

- **Runs and recovery.** The [run contract](../../core/src/adapters/wire/run.rs) tracks attempts, grants and effect receipts. [Crash recovery](engine.md#crash-recovery-for-unfinished-tool-calls) records uncertain outcomes before a session resumes. The [panic handler](../../core/src/platform/panics.rs) writes `last-panic.json` for the next start.
- **Events and settings.** The [event stream](events.md) uses a sequence cursor to resume after disconnection. [Settings](../../core/src/platform/settings.rs) keep revisions for rollback and check `If-Match` against the current `ETag` before a write.
- **Model calls.** The [Magpie client](../../core/src/platform/models/model/magpie.rs) records usage in `public.model_calls`. A missing token count stays unknown. The [cache analysis](../../core/src/platform/models/model/cache.rs) uses the gateway's reported prompt-cache data. The [`cache_breaks` tool](../../core/src/adapters/tools/cache_breaks.rs) reads only the calling agent's conversations. [RIYA](../../model-gateway/README.md) is the planned model gateway.
- **Quota history.** [Quota sampling](../../core/src/platform/models/quota.rs) uses the gateway's cached readings about every ten minutes and keeps them for 14 days in `public.quota_samples`. Rates over five hours and seven days count rises above the high water mark since the last reset. Repeated readings count once. A window with fewer than two samples or a stale last sample has no rate.

## Reference docs

- [Runtime and wire protocol](engine.md), [mock gateway](mock.md) and [benchmark history](bench.md)
- [Memory](pages.md), [World](world.md) and [permissions](permissions.md)
- OpenAPI contracts for [memory](../../contracts/openapi/memory.yaml), [World](../../contracts/openapi/world.yaml) and [permissions](../../contracts/openapi/permissions.yaml)
