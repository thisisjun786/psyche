# Shared contracts

> [Psyche modules](../docs/development/modules.md#core-and-terminal)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- Owns OpenAPI specifications (`openapi/`), shared model effort constants (`models/efforts.json`) and runtime frame contracts (`agent-runtime/lina/frames.ts` and `core/src/adapters/wire/frame.rs`).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- [`openapi/`](openapi/) contains `memory.yaml`, `permissions.yaml` and `world.yaml`.
- `module-graph.json`: machine-readable DAG of the ten product modules and their allowed dependencies (`python3 scripts/ci/check_module_graph.py`).
- `models/efforts.json` defines the shared reasoning-effort vocabulary.
- [`crates/masking/`](../crates/masking/README.md) holds the `psyche-masking` crate and its test inputs.

## Verification

- `cargo check --workspace --tests`
- `cargo test --locked -p psyche-masking`
- `python3 scripts/ci/check_module_graph.py`
