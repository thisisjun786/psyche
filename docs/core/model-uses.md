# Model choices for sessions, direct subagents, and World

> [Agent runtime (Icarus)](../../agent-runtime/README.md) · [Core and product responsibilities](../../README.md#what-belongs-here)

The [imported settings readers](../../core/src/platform/settings.rs) read `model_uses` from the newest saved revision. The [Psyche Core](../../README.md#what-exists-today) is planned. This page describes the stored choices and runtime behavior. A product supplies its own settings API.

## Read the choices

For example, the following settings give a direct subagent of size `S` its own model and reasoning effort.

```json
{
  "model_uses": {
    "subagent": {"S": {"model": "model-a", "reasoning_effort": "low"}}
  }
}
```

The [shared reasoning effort list](../../contracts/models/efforts.json) contains `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. Individual models may support fewer levels. The [embedding index](pages.md#vector-index) has its own model and width.

## The judge model

`model_uses.judge` names the model that checks an agent's reply before it is sent. The reply of a turn that used a tool is [not checked](world.md#per-request-private-state-slot).

```json
{"judge": {"model": "model-a", "reasoning_effort": "low"}}
```

A `null` judge is the default. No check runs, and agents receive no [private feeling](world.md#per-request-private-state-slot) in their requests.

## Choose a model for a direct subagent

`subagent_models` reads `model_uses.subagent` as a map of sizes to model choices. With no mapping it returns an empty map. Here is a `model_uses` value with two choices.

```json
{
  "subagent": {
    "S": {"model": "model-a", "reasoning_effort": "low"},
    "L": {"model": "model-b", "reasoning_effort": "medium"}
  }
}
```

Each item in a `task` call accepts an optional `size`. The only values are `S`, `M` and `L`, in uppercase. For example, this call starts two subagents.

```json
{
  "context": "Check the samples.",
  "tasks": [
    {"task": "Check the labels.", "solutionSpace": "one check", "size": "S"},
    {"task": "Check the dates.", "solutionSpace": "one check"}
  ]
}
```

The [engine](engine.md#subagents) looks up the size in `open.subagents.models`. With the choices above, the first item uses `model-a` at `low`. The second inherits the model and effort of the active turn, as would an item marked `M`. A choice leaves the parent model, permissions, holds, concurrency and [request limits](../../core/src/talk/subagent.rs) unchanged.

The [usage frame](../../core/src/adapters/wire/frame.rs) identifies the `model` and `reasoning_effort` used. `selection` names the rule (for example, `subagent.S`) or the reason for inheritance (`inherit:omitted` or `inherit:unmapped:M`). In the imported ledger each subagent request belongs to the parent `turn_id` with purpose `subagent`. Usage contains gateway token counts and optional cost and stays null when the gateway reports none. Subagent requests leave the parent's last usage and compaction threshold alone.

## Conversation model lifetime

The original integration considered keeping the initial model for the lifetime of a conversation ([#2167](https://github.com/lina-system/lina/issues/2167)). The adopted design instead saved `world.agents.(model, reasoning_effort)` in `talk.turns` when each turn was queued ([#2291](https://github.com/lina-system/lina/issues/2291)). A message that joined a queued or running turn kept that pair. The next new turn picked up settings changes even after compaction or a restart. Changing the model left `persona`, memory, grants, and unfinished work untouched.

## Change the goal entry

The retained `goal_model` reader returns the optional `model_uses.goal` override from the newest settings revision. In the original integration, setting the entry to `{"model":"model-b","reasoning_effort":"high"}` changed the next goal wake without altering queued turns. Setting it to `null` restored the agent's defaults. The product owns the settings write and wake logic.

## World steps

World steps do not use `model_uses` overrides or a pre-call spending allowance ([#1951](https://github.com/lina-system/lina/issues/1951)). Every step resolves its model tier and effort from the single `TABLE` in `crates/world/src/world/models.rs` via `WorldClient::send` (`core/src/platform/models/model/world.rs`): `inner_judgment`, `day_generation`, `speak_check`, `pair_exchange`, and `picture_review` use the configured cheap model at `low`; only `owner_text` uses the stronger model at `medium`.

Each physical World request leaves one `public.model_calls` row carrying `selection = 'world:<step>'`, `run_id = <activity>`, `request_id` (also sent as `x-lina-request-id`), `model`, `reasoning_effort`, and `agent_id`, including retries, cancelled calls, silent checks, and failed reviews. Group [World usage](world.md#model-routing-and-usage-logging) by day, step, model, and agent. Missing cost stays `null`. When World is off, `WorldClient` sends no request.
