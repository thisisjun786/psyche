# Working on Psyche

Psyche is a multi-server agent system. It supplies the engines and core slot a product needs to run agents,
starting on one computer and growing as designated worker servers are attached
([0011](docs/decisions/0011-one-hub-many-workers.md)).
Read the nearest `README.md` or `AGENTS.md` before changing a crate.

In `thisisjun786/psyche`, all GitHub issues and comments, pull request titles and descriptions, commit messages, code, and public repository documentation MUST be written in English.
Korean is allowed only in human-facing maps and decision records under `.design-map/`, in `docs/DESIGN-MAP.md` (the summary generated verbatim from `.design-map/`), and in chat replies to the user.

## Design map (single source of truth)

- Architectural intent, anti-shallow acceptance criteria, and evidence live in [`.design-map/map.json`](.design-map/map.json) (rules in [`.design-map/POLICY.md`](.design-map/POLICY.md), generated summary in [docs/DESIGN-MAP.md](docs/DESIGN-MAP.md)).
- Without another install, `cargo run -p psys-harness --bin psyche-design-map -- check` checks the map, and `brief <id> --agent` prints a card.
- For the web viewer, install the optional helper CLI from `https://github.com/thisisjun786/design-map` (`npm i -g git+https://github.com/thisisjun786/design-map.git`, or invoke `node <design-map>/bin/design-map.mjs`). Without the CLI installed, read `.design-map/map.json` and the referenced `.design-map/evidence/` JSON files directly to satisfy the same Pre-Code Gate.
- Before implementing a mapped item, confirm `dialogue: aligned`, open/reuse its issue with `design-map issue open <id> --doc "$(mktemp)"`, review its brief (`design-map brief <id> --agent` or `.design-map/map.json`), and satisfy its Pre-Code Gate. Keep completed cards as `verified` (never delete them). Do not write long spec docs; keep `docs/decisions/` constitutional-only.
- Edit only paths under `live_paths`. Never treat `ignore_paths` as a specification.
- On feature branches, update the map, decisions and evidence under `.design-map/` and run `bash scripts/ci/check_design_map.sh`. To preview, run `design-map build --out "$(mktemp -d)"` and open the viewer it reports.
- At the end of a work cycle and before a new design dialogue, run `gh workflow run sync-design-map-doc.yml`, never per merge. [Sync design map summary](.github/workflows/sync-design-map-doc.yml) renders and verifies the latest `main` with `bash scripts/ci/check_design_map.sh --write-doc` and maintains one summary-only pull request. The repository secret `DESIGN_MAP_SYNC_TOKEN` needs Contents and Pull requests write access to this repository so checks start automatically. Do not substitute the default workflow token. GitHub holds those runs for manual approval.

## Names

The names of [Brand v1.2](docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names) are canonical: **1 Kernel · 2 Engines · 12 Modules**. Use them in new code, documents and cards.

- **Pieria** is the kernel: **Core Slot**, **Icarus** (runs a session) and **Daedalus** (steps and evidence of a goal).
- **Moirai** is the agent engine: **Clotho** (world and spaces), **Lachesis** (behavior and persona) and **Atropos** (memory).
- **Gaia** is the foundation engine: **Mnemosyne** (storage), **Themis** (methods), **Rhea** (models), **Theia** (screens), **Phoebe** (several computers) and **Tethys** (messages).

These three only group modules. The module is the unit that is replaced, owns records and stays free of cycles. Name new packages by the [package rules](docs/decisions/0013-twelve-modules-three-axes-four-layers.md#package-names), and never create an empty one.

The five retired module names of [0013](docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names) leave the code before `0.0.1`. Never add one, and add no alias, fallback or compatibility code for one. Only the groups Pieria and Moirai keep their names, and a migration that has already run keeps its text. The paths below are current.

## Find the owner (live Rust workspace)

| Change | Start here |
| --- | --- |
| Built-in Psyche Core CLI, terminal, T3 and presets (`psyche`) | `apps/psyche-core/` |
| Memory evaluation of Psyche Core, never published (`memory-eval`) | `apps/psyche-core/evaluation/` |
| Product declaration contract (`made_for`, agents, features) | `crates/contract/` |
| Assembly any core can use: privacy exclusions, background supervision, engine rights, withdrawal, job slots | `crates/kit/` |
| Hub, workers on other computers, job leases and stops (Phoebe) | `crates/fleet/`, `crates/fleet-pg/` (tables in `crates/storage/migrations/fleet/`) |
| Scheduler clock, approval relay and delivery ledger (Tethys) | `crates/backend/` |
| Messengers and outgoing mail (Tethys) | `crates/channel/`, `crates/channel-telegram/`, `crates/channel-mail/` |
| Reading messages in without sending (Tethys) | `crates/ingest/`, `crates/ingest-pg/` |
| Connector programs of the owner, for Tethys and Theia | `crates/connector-runner/` |
| Seeing and operating screens (Theia) | `crates/surface/`, browser pages in `crates/surface-browser/`, desktops in `crates/surface-desktop/` (Swift library in `crates/surface-desktop/macos/`) |
| Originals of what was on a screen or heard, and their PostgreSQL store (Theia, Mnemosyne) | `crates/capture/`, `crates/capture-pg/` (tables in `crates/storage/migrations/capture/`) |
| Steps and evidence of a goal, design maps (Daedalus) | `crates/harness/` (design maps in `crates/harness/src/design_map/`) |
| Second core that CI runs without Psyche Core | `crates/second-core/` |
| Umbrella package `psyche-system`: core slot and Icarus, and a feature for every other module | `crates/psyche-system/` |
| Runtime orchestration, compaction and child sessions (Icarus) | `crates/runtime/`, `crates/loop/`, `crates/outlets/`, `crates/types/` |
| Session journal, permissions, model calls, tools | `crates/record/`, `crates/permission/`, `crates/model/`, `crates/tools/` |
| Model calls of worker computers through the hub (Rhea) | `crates/model-relay/`, `crates/model/src/relay.rs` |
| Embedding and reranking models on this computer (Rhea) | `crates/embed/` |
| Agent instructions and behavior plugs (Lachesis) | `crates/behavior/` |
| Memory, recall and PG recall store (Atropos) | `crates/cognition/` (`crates/cognition/src/mind/`, `crates/cognition/src/moirai/`), `crates/recall-pg/` |
| The living field: domain zone, daily life and world simulation (Clotho) | `crates/world/` (`crates/world/src/life/`, `crates/world/src/draw/`) |
| Git server: repositories, issues, pull requests, checks (Mnemosyne) | `crates/storage/src/forge/`, `apps/psyche-core/src/git/` |
| Git sync with GitHub or another host, and merging there | `crates/git-sync/` |
| Database migrations, PG seat store and large files (Mnemosyne) | `crates/storage/`, `crates/seat-pg/` |
| Conversations in PostgreSQL (`psyche_session`, Mnemosyne) | `crates/session-journal-pg/` |
| What is collected to teach models later (Mnemosyne) | `crates/corpus/`, `crates/corpus-pg/` |
| Choosing and pinning methods, request sorting (Themis) | `crates/method/` |
| Skills, work kits and scenarios of the official packs | `crates/packs/psys-pack-coding/`, `crates/packs/psys-pack-general/` |
| Shared schemas, masking and mock gateway | `contracts/`, `crates/masking/`, `crates/mock-gateway/` |
| Plans for model gateway and terminal screen | `model-gateway/`, `terminal/` |

## Add a part

- Ship a new part with at least one real call path from `psyche-system`, `psyche-core` or `second-core` in the same pull request.
  Do not leave the wiring to a follow-up. `check_packages.py` refuses a library that none of them uses.
- Keep `crates/outlets/` small. It holds only contracts that several modules share. A contract of one module belongs in that module's crate.
- List a new crate once in [`contracts/module-graph.json`](contracts/module-graph.json) with the crates it may use. Every dependency check reads that file.

## Live model baseline

Route live model calls in Psyche tests, benchmarks, and evaluations directly through Rhea, Psyche's built-in provider layer. Choose a supported route for the run, such as ChatGPT Direct HTTP with `gpt-6.2-sol` for high-parallelism runs, `experiential/deepseek-flash-latest` for DeepSeek baselines, or an official provider CLI or API route. Use the exact same model and reasoning effort across all systems compared in a run.
Keep live calls on Rhea routes and exclude external proxy gateways. Never commit or print credentials.
Before a large multi-case benchmark, run a 3–5 case pilot with a hard budget cap and adaptive backoff for HTTP 429 responses. Keep the budget cap and backoff in place for the full run.
Agents that write code or tests follow separate model selection rules.

## Run a focused check

During local iteration, stay fast with crate-scoped builds instead of rebuilding the whole workspace:

- Type-check a single crate: `cargo check -p <crate>`
- Run unit tests for one crate: `cargo nextest run -p <crate>` (or `cargo test -p <crate>`)
- Cache compilations locally when installed: `RUSTC_WRAPPER=sccache`
- Before opening a PR, run `cargo nextest run --locked --workspace` (or `cargo test --locked --workspace`) and `cargo test --locked --workspace --doc` to cover all workspace crates and doctests.

See [current gaps](docs/development/not-running-yet.md) for builds and checks that do not run yet.

For documentation and repo invariants:

```sh
python3 scripts/ci/check_doc_paths.py
python3 scripts/ci/check_psyche_alone.py
python3 scripts/ci/check_ported_notices.py
python3 scripts/ci/check_module_graph.py
python3 scripts/ci/check_icarus_layers.py
python3 scripts/ci/check_packages.py
```

The [workflow](.github/workflows/ci.yml) gives the full Checks and Toolbox commands.

## Decisions that need judgment

- Describe the second product that could use a proposed feature unchanged.
  Keep product roles, accounts, goals and screens with the host. Coordination across machines belongs to Psyche:
  one hub decides, and designated workers connect out to it. One computer must keep working with no setup.
- Trace who may read a record and who can commit it. An engine's proposal
  cannot grant permission. Preserve the core's ability to stop work.
- If a call ends without a receipt, establish what happened before retrying
  an external action. Cover the uncertain outcome in a test.
- The safety floor ([0010](docs/decisions/0010-protect-the-act-not-the-tool.md)) and ordinary coding carry equal weight.
  A false block, false mask or needless prompt on ordinary coding or everyday input is a release-blocking defect.
- Use the narrowest protection that covers the harm. Never refuse startup, ban a folder, disable all tools
  or block a whole tool when one path, call or value can be protected.
- The owner added two gates beside the floor, both defaults that a product can change ([0010](docs/decisions/0010-protect-the-act-not-the-tool.md#the-data-folder-of-a-core-has-three-zones)):
  in the data folder of a core, secret keys, cookies and raw database files are closed, ordinary settings are confirmed, and the agent's skills and memory are open.
  Signing in, switching accounts and signing out are confirmed.
- Never judge meaning, intent, tone, sensitivity, a correction, a promise or small talk with a list of words or phrases in code. A judge model decides by
  written criteria, and you improve the criteria ([0010](docs/decisions/0010-protect-the-act-not-the-tool.md#no-word-list-decides-what-a-sentence-means)).
- Automatic runtime masking is off by default. Only the owner brings back a rule.
- Add no default spending, token, call or daily limit, no default cap on messages an agent sends first, subscription cutoff, model-option refusal or arbitrary time or count limit.
  Keep receipts and the guard against endless consecutive failures. A product switches on the gates it wants ([0010](docs/decisions/0010-protect-the-act-not-the-tool.md#no-built-in-limits-on-spending-options-or-time)).
- The floor is three items: stop and no automatic repeat of an external act with an unknown outcome, confirmation for
  wiping a whole system and for outward acts a product names, and other people's data kept apart.
- Add no security, privacy, ethics, terms, expiry, cascading deletion or "non-sensitive only" condition to a
  specification, code or review, and shrink no feature for one, unless the owner asked. Outside the floor such a
  constraint is rejected in a pull request or review without the owner's explicit approval.
- If you see a truly large risk, write one line at the end of your report. Do not stop the work or add code for it.
- Originals have no expiry date, and the model deletes with plain tools when the conversation calls for it
  ([0001](docs/decisions/0001-forget-originals-keep-later-understanding.md)). `delete_messages` does this for conversations. The older
  withdrawal of engine records is stricter. Do not extend that.
- Products customize Psyche's open default preset with settings and never tighten it.
- Command readers and any masking rule prevent accidents. They do not contain hostile code. Use an explicit sandbox when
  containment is wanted, and never chase obfuscated or theoretical parser bypasses at the expense of ordinary work.
- Decline an automated or human safety finding unless it shows a realistic input that breaks the floor. Reply
  `Declined: <reason>` naming the ordinary use a fix would harm, then resolve the thread. Do not add defensive code
  or edge-case patches for theoretical bypasses. Ordinary bugs still get fixed.
- Keep engine crates independent of `apps/psyche-core/`. The whole repository is AGPL-3.0-only with a
  commercial licence, so third-party dependencies must stay permissive, never GPL or AGPL
  ([0009](docs/decisions/0009-agpl-dual-license-and-cla.md)).

Use the [module map](docs/development/modules.md) for ownership details and
the [decision records](docs/decisions/README.md) for durable boundary rules.
