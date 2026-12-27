# Model gateway (RIYA)

This folder has no code yet. Psyche currently relies on an external gateway, Magpie.

The runtime requests each model call. The gateway will send it to the model and account the core chose, then return the answer and report usage. Provider keys stay outside the runtime.

If the chosen model or account is unavailable, the gateway reports the failure. Only the core can decide to switch models or accounts, retry or stop.

[How the engines and core share responsibility](../docs/decisions/0034-psyche-proposes-core-commits.md)
