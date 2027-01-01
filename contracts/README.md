# Shared contracts

> [Psyche modules](../docs/development/modules.md#core-and-product-contract)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- Owns the host pipe, the Outlet contract and the shared model effort constants (`models/efforts.json`).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- [Host pipe v1](host/README.md) defines the common JSONL requests, events and tests for one local session.
- `module-graph.json`: the one list of modules, their crates and the workspace crates each may use. `check_module_graph.py` and `check_icarus_layers.py` in `scripts/ci/` both read it ([CI](../docs/development/ci.md#the-crates)).
- [`outlets.json`](outlets.json): every Outlet a Plug can stand in, with its fields, limits and fallback. It is written by [`psys-outlets`](../crates/outlets/README.md#compare-contracts), so change the code and not the file.
- [Coding ergonomics samples](ergonomics/README.md): ordinary commands, code and text that no safety rule may block or change.
- `models/efforts.json` defines the shared reasoning-effort vocabulary.
- [`crates/masking/`](../crates/masking/README.md) holds the `psys-masking` crate, the default text policy.

## Verification

- `cargo check --workspace --tests`
- `cargo test --locked -p psys-masking`
- `cargo test --locked -p psys-outlets --test contract`
- `python3 scripts/ci/check_module_graph.py`
- `python3 scripts/ci/check_ergonomics.py`
