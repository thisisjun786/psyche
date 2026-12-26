# Working on Psyche

Psyche supplies the parts a product needs to run an agent on one computer.
There is no standalone application to start yet. Read the nearest AGENTS.md
before changing a component.

## Find the owner

| Change | Start here |
| --- | --- |
| Sessions, model calls, tools and wire frames | `agent-runtime/` |
| Instructions shared by products | `behavior-engine/prompts/base/` |
| Recall and ranking | `crates/cognition/` |
| Simulation | `crates/world/` |
| Database, migrations, files and recovery | `crates/storage/` |
| Skills, workflows, kits and scenarios | `crates/method/` |
| Shared schemas and masking | `contracts/` and `crates/masking/` |
| Inherited permission, memory and identity code | `core/` |
| Plans for model routing and the screen | `model-gateway/` and `terminal/` |

## Run a focused check

From the root, `cargo test --locked --workspace` covers storage, cognition,
masking and the mock gateway. The inherited core is excluded. World and the
recovery CLI still depend on it. See [current gaps](docs/development/not-running-yet.md).

For the separate runtime, enter `agent-runtime/`, run `bun install`, then
`bun lina/build.ts` to build or `bun test lina/test` for protocol tests.
The [runtime guide](agent-runtime/AGENTS.md) lists the package checks.

For documentation, run `python3 scripts/ci/check_doc_paths.py` from the root.
For the checker itself, run `python3 -m pytest tests/ci/test_check_doc_paths.py`.
The [workflow](.github/workflows/ci.yml) gives the full Checks and Toolbox commands.

## Decisions that need judgment

- Describe the second product that could use a proposed feature unchanged.
  Keep product roles, accounts and coordination across machines with the host.
- Trace who may read a record and who can commit it. An engine's proposal
  cannot grant permission. Preserve the core's ability to stop work.
- If a call ends without a receipt, establish what happened before retrying
  an external action. Cover the uncertain outcome in a test.
- Distinguish inherited behavior from what builds today. Mark planned work
  explicitly and update affected guides when moving a component.

Use the [module map](docs/development/modules.md) for ownership details and
the [decision records](docs/decisions/README.md) for their rationale.
