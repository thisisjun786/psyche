<!-- SPDX-License-Identifier: MIT -->
# RIYA

RIYA is Psyche’s built-in model gateway.
It runs inside [`psyche-model`](../crates/model/README.md) at the model Outlet used by Icarus.
The core selects a model, endpoint and account. RIYA sends one request
to that endpoint with the selected account's key. It never follows redirects,
selects an alternative or retries on its own. Only the core decides whether
to try again or stop.

## Choose a route

Set `PSYCHE_GATEWAY=RIYA` for an OpenAI-compatible Chat Completions provider.
Keep the provider key alone on one line in a private file outside the agent's
working folder and session store. Give the core a reference to that file.
RIYA reads it once when opening the gateway. Use a nonsecret account label
for receipts. The key determines which account is billed.

Keep the file out of reach of tools. An unrestricted shell runs with the
user's file access. Do not approve commands that can expose the key. The core
can mask the file reference, but it does not have the key to redact arbitrary
shell output.

This example assumes the key is already in your private settings directory.

```sh
export PSYCHE_GATEWAY=RIYA
export PSYCHE_FORMAT=openai-responses
export ICARUS_BASE_URL=https://api.experientiallabs.ai/v1
export ICARUS_API_KEY="RIYA_FILE:$HOME/.config/psyche/experiential.key"
export RIYA_ACCOUNT=research
psyche run --model deepseek-flash-latest --effort high "Say hello."
```

Use HTTPS except for a loopback test server. The journal keeps the Responses
format. For each attempt the [transport](../crates/model/src/live/transport.rs)
converts that request to Chat Completions, including tools and structured
answers. RIYA keeps
provider reasoning in opaque blocks for replay with the same endpoint,
account and model. It never displays those blocks as answer text. Unsupported
history, such as encrypted Responses reasoning, fails before dispatch.
Use a fresh session when changing formats. A conflicting model or account
in the response stops the call.

For a separate gateway such as Magpie, set `PSYCHE_GATEWAY=external` (the default), its
`ICARUS_BASE_URL` and its own `ICARUS_API_KEY`. This mode supports Messages
and Responses. It rejects RIYA key references. A failed request leaves the
selected mode unchanged.

## Check a receipt

The [model Outlet](../crates/model/README.md) reports cumulative token counts.
A stop closes the stream. A missing final marker or a provider error prevents
tool dispatch. Both paths retain the latest reported usage. Unknown amounts
stay absent, including charges the provider only sends at the end.

A host can attach `Gateway::with_riya_receipts` to receive a `RiyaReceipt` per
attempt, including cancellation and drop. It pairs the measurement with
inclusive prompt tokens and the provider's decimal USD charge from
`usage.cost_usd` or `usage.cost`. The built-in journal stores the model, account,
timings and normalized counts. Its current format has no monetary field.
Only the [core](../docs/decisions/0034-psyche-proposes-core-commits.md) commits records.

Run the gateway and [core integration tests](../apps/psyche-core/tests/background.rs)
against local test providers from the workspace root.

```sh
cargo test --locked -p psyche-model --lib
cargo test --locked -p psyche-core --test background
```

The separate [recovery check](smoke.py) expects four failed attempts
followed by a successful second run. It can fail when resuming the session
consumes the scripted success before the new request.

```sh
cargo build --locked -p psyche-core -p psyche-tools -p psyche-mock-magpie
python3 model-gateway/smoke.py
```
