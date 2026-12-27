# Shared contracts

> [Psyche modules](../docs/development/modules.md#core-and-product-contract)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- Owns OpenAPI specifications (`openapi/`), shared model effort constants (`models/efforts.json`) and runtime frame contracts (`core/src/adapters/wire/frame.rs`).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- [Host pipe v1](host/README.md) defines the common JSONL requests, events and tests for one local session.
- [`openapi/`](openapi/) preserves the original product’s memory, permissions and world APIs. Their routes belong to that product.
- `module-graph.json`: machine-readable DAG of product modules and their allowed dependencies (`python3 scripts/ci/check_module_graph.py`).
- [`outlets.json`](outlets.json): every Outlet a Plug can stand in, with its fields, limits and fallback. It is written by [`psyche-outlets`](../crates/outlets/README.md#compare-contracts), so change the code and not the file.
- `models/efforts.json` defines the shared reasoning-effort vocabulary.
- [`crates/masking/`](../crates/masking/README.md) holds the `psyche-masking` crate and its test inputs.

## Verification

- `cargo check --workspace --tests`
- `cargo test --locked -p psyche-masking`
- `cargo test --locked -p psyche-outlets --test contract`
- `python3 scripts/ci/check_module_graph.py`
