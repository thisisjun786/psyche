# RIYA

RIYA is Psyche’s model gateway. Its implementation is planned. Today Icarus calls an external gateway such as Magpie. The [mock server](../crates/mock-gateway/README.md) provides scripted replies for tests.

The runtime requests each model call. The gateway will send it to the model and account the core chose, then return the answer and report usage. Provider keys stay outside the runtime.

If the chosen model or account is unavailable, the gateway reports the failure. Only the core can decide to switch models or accounts, retry or stop.

[How the engines and core share responsibility](../docs/decisions/0034-psyche-proposes-core-commits.md)
