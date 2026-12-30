# Psyche Documentation & Anti-Shallow Policy

`.design-map/` is the single source of truth for Psyche's architectural intent, anti-shallow acceptance criteria, external code-matched evidence, and decision history. `docs/DESIGN-MAP.md` is generated directly from `.design-map/` and must never be edited by hand.

## Rules

1. **Constitutional ADRs only (`adr_mode: constitutional-only`):** `docs/decisions/` keeps only durable boundary records (safety, balance between safety and ordinary use, withdrawal, core/product ownership, contract versioning, licensing). Never add feature specs or routine design notes there.
2. **No long spec docs (`long_spec_docs: forbidden`):** Capture module mechanisms and cross-cutting guardrails in normalized `.design-map/map.json` cards within the strict length ceilings (`scene` <= 140, bullets <= 110, `current_gap` / decision lines <= 160).
3. **Anti-shallow Pre-Code Gate & Issue Lifecycle:** Before implementing any mapped item:
   - Confirm `dialogue` is `aligned` (never implement while `dialogue: needed` or an open `gate` references the item).
   - Run `design-map issue open <id> --doc "$(mktemp)"` to open (or reuse) its GitHub tracking issue and record its number in `.design-map/map.json`, then run `design-map brief <id> --agent` (CLI: `npm i -g git+https://github.com/thisisjun786/design-map.git` or `node <design-map>/bin/design-map.mjs`; on a fresh checkout without the CLI, read `.design-map/map.json` and `.design-map/evidence/` directly).
   - Read every referenced `.design-map/evidence/*.json` file and map each mechanism 1:1 to types, functions, or outlets inside `live_paths`.
   - Address every `not_enough` failure mode structurally before writing code.
   - Write failing `(test)` cases for `done_when` first, then implement.
4. **Live vs. legacy boundaries:** Edit only paths under `live_paths`. Never treat `ignore_paths` as specifications.
5. **Proof required for `verified` (never delete completed cards):** Close the tracking issue via `Closes #<n>` in the PR, keep the card permanently in `.design-map/map.json` as regression armor, and promote its status to `verified` only with `proof: { commit, checked_at, evidence }` citing a real commit SHA and passing verification output.
6. **Zero drift:** Every Cargo workspace member in `Cargo.toml` must be covered by `engines[].live_paths`, and every `live_paths` entry must exist on disk. Feature PRs run `bash scripts/ci/check_design_map.sh` and leave `docs/DESIGN-MAP.md` to the publisher. CI builds and verifies a temporary summary. After a merge, the publisher runs `bash scripts/ci/check_design_map.sh --write-doc` on the latest `main` and submits only the generated summary for the required checks and review.
7. **Fast local Rust builds:** Iterate with `cargo check -p <crate>` and targeted `cargo nextest run -p <crate>` (or `cargo test -p <crate>`) instead of full workspace rebuilds. Use `RUSTC_WRAPPER=sccache` locally when `sccache` is installed, and run full `cargo nextest run --locked --workspace` plus `cargo test --locked --workspace --doc` before pushing.
8. **Two-sided safety cards:** A card that blocks, masks or asks names both the harm it stops and the ordinary work it must not touch, with a `(test)` for each. Fix the rule itself instead of adding patches for one syntax, bypass or false positive at a time. The floor is the closed list in [0010](../docs/decisions/0010-protect-the-act-not-the-tool.md).
