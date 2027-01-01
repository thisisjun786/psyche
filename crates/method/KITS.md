# Work kits

> [Themis](README.md)

These manifests describe how a host packages work for a worker. Call [`Manifest::parse`](src/format/manifest.rs) with the folder name and manifest text. Each kit is one folder in a pack, `crates/packs/<pack>/kits/<kind>/`, with four parts. The [coding pack](../packs/psys-pack-coding/README.md) and the [general pack](../packs/psys-pack-general/README.md) hold the official ones.

| Part | Where | What it holds |
| --- | --- | --- |
| Skills | Folders in the `skills/` of the same pack that the manifest names | The way into the kit: `SKILL.md` files, playbooks and principles. Skills stay in one place, so two kits can share one. |
| Code | `scripts/` in the kit's skill folders | Scripts, checks and small tools the skills call. A skill's files reach the host and the run at one version, so a run can try the check the host runs again. |
| Manifest | `manifest.yaml` | What the kit needs and what it may do. |
| Sample config | `config.sample.yaml` | A YAML mapping a new user can run the kit with. One owner's accounts, characters and thresholds are owner data in host storage and never sit in the kit. |

Review kit changes through a pull request. Keep shared kits immutable at runtime.

## The manifest

A host parses a manifest from the text its build holds. Every key is required except `writes`, `spend_limit`, `unavailable` and `context`, and an unknown key is refused, so a kit states what it does not use with an empty value.

```yaml
kind: sample
skills:
  entry: [start]
  listed: [measure]
  on_request: [panel]
  never: [desk-only]
tools: [read, bash]
machine: {gpu_memory: 24000}
outbound: [rental.example]
writes: [upload]
secrets: [RENTAL_KEY]
spend_limit: budget
paid_tools:
  - {tool: gpu.rent, service: rental, kind: metered, price: {per_gpu_minute: 20000}}
checks:
  proof: [artifacts, {rerun: measure/scripts/sizes.sh}]
  judged: [vote]
result: {artifacts: [images]}
origin: {approval: merge, sandbox: true}
```

| Key | Meaning |
| --- | --- |
| `kind` | The kind of work. It equals the folder name. |
| `unavailable` | Optional `{code, reason}` for a kit no run may use yet, such as one whose service terms are not confirmed. The host refuses its tasks and its queued runs with both values. Without the key the kit is available. |
| `skills.entry` | Skills that are always on, through the worker prompt. At least one. |
| `skills.listed` | Skills in the run's skill list: names, or `all` for every skill of the chosen packs except the entry skills of the other kits. |
| `skills.on_request` | Skills given only to a run whose task names them. |
| `skills.never` | Skills no run of this kit is given, also when another skill calls them. |
| `tools` | The tools the kit's skills use. |
| `machine` | What the machine must have, in the fields a task's needs use (`os`, `memory` and `gpu_memory` in MiB, `permissions`, `steady`, `fast_link`). `{}` for none. |
| `outbound` | Hosts a run may send to, besides the host and the model gateway. It covers sending only: what a run may read is a separate matter the manifest does not state. |
| `writes` | Optional list of operations implemented by trusted adapters. Omitting it allows no kit writes. The code kit declares `git_push`, `pull_request` and `merge`. The image kit declares `upload`, `mail_send`, `message_send` and `order_place`. The browser kit declares none. The host checks operation arguments and approvals separately. |
| `secrets` | Names of the secrets the kit reads. The owner's config says which stored secret each name is. |
| `spend_limit` | Optional. `budget` says that the kit expects a budget the person set, `none` that it expects none. It is a note for the product and limits nothing. |
| `paid_tools` | Each unique `tool` names a `service`, `kind: metered` and optionally a `price` with one whole-number rate, `per_call` or `per_gpu_minute`. Zero is free. |
| `checks.proof` | Deterministic checks the host runs again or verifies itself: `forge` (the forge's check of the branch), `artifacts` (the files the result names), `rerun: <skill>/<path>` (a script one of the kit's skills ships, by its path under `skills/`). |
| `checks.judged` | Checks a model judges, by name. |
| `result.artifacts` | What a finished run names under `artifacts` in `RESULT.md`. |
| `origin` | Where the kit comes from. Bundled kits use only `approval: merge` and `sandbox: true`. A plugin requires a public HTTPS `source`, a 40-digit hexadecimal `commit`, `approval: owner` and `sandbox: true`. The host verifies provenance independently. |
| `context` | Optional. How an agent works with the kit in a conversation, described below. |

```yaml
context:
  about: Look into a question and write up the findings
  tools: {needs: [read, web_search], also: [web_fetch, write]}
  opening: {budget: 400, include: [working.md]}
  run: [working.md]
  tiers: {run: medium, background: low}
```

`about` is the kit's line in an agent's table of contents, at most 80 characters. `tools` uses the core's tool names, unlike the top-level `tools`. A session without one of `needs` does not offer the kit. `opening` names the pages that join a conversation, all of them in full. Its optional `budget` is the size in characters that the author aims for, and a longer text is no fault. `run` names the pages of a dedicated run. `tiers` holds optional hints of `low`, `medium` or `high`. Psyche Core raises the effort of a dedicated run to `run` and does not use `background` yet. A new kit with a context also lists its pages in the `src/lib.rs` of its pack.

The reader enforces these rules.

- A name (a kind, skill, tool, secret, step, check or artifact) is 1 to 64 ASCII letters, digits, `.`, `_` and `-`, and starts with a letter or digit. It is a YAML string, so a name such as `123` or `null` is written in quotes.
- A skill stands in one of the four skill lists, once.
- A host is a name and nothing else: no scheme, port, path or wildcard. It is at most 253 characters, in labels of 1 to 63 letters, digits and `-` that neither start nor end with `-`, and it is a name a URL can carry. It is no address, so its last label is not a number, and no name of this machine or its private network (a single label, `localhost`, `.local`, `.internal`, `.home.arpa`). It is held in lowercase, so two spellings that differ only in case are one host.
- `checks` names at least one check. A check a model judges can only be written under `judged`, so it is recorded as judged and never counts as proof.
- A `rerun` script belongs to a skill the kit gives a run. Its path is names joined by `/`, so it stays inside that skill's folder. The manifest names the script only, with no arguments.

## What the manifest does not do

A manifest declares. It approves nothing and runs nothing.

- **Spending.** Psyche limits no spending. `spend_limit` sets no amount, and a declared tool is only priced. A product that wants a spend gate switches on its own.
- **Sending.** `outbound` names candidates. Listing an operation in `writes` cannot remove its approval requirement. For mail and messages, the host checks `attachments` as a list of `{name, content}` with base64 content. Reject paths, links and alternate attachment keys. Show each recipient as text or `{email, name}`, individually or in lists, optionally grouped by `to`, `cc` and `bcc` under `recipients`. Reject recipients hidden in field names.
- **Browser profiles.** No key names one, in a manifest or a config. A task names an account in `plan`, the host finds its profile and keeps it in `needs.browser`, and only the node that holds the profile knows its folder.
- **Outward steps.** A kit has no list of steps to ask about first. What needs an approval is the core's to say.

The manifest is the ceiling, and the owner's config chooses inside it. A config says which stored secret a declared name is, which declared paid tools and sources are on, and the owner's order and thresholds. It adds no host, paid tool, secret name or machine permission: those come from the manifest alone, and a kit gains one through a pull request.

## Which skills a run is given

For one skill, the skills the task names and the kits shipped beside this one decide:

1. A skill under `never` is not given.
2. A skill under `entry` is given.
3. A skill under `on_request` is given only when the task names it.
4. When `listed` is `all`, any other skill is given unless another kit names it under `entry`. A skill another kit only lists is still given.
5. When `listed` holds names, any other skill is given only when `listed` names it.

The same answer applies to a skill another skill calls.

## Checks on the packs

`crates/method/tests/shipped.rs` reads the kit folders of every pack and fails when one lacks a part: a manifest whose `kind` is the folder name, a sample config that is a YAML mapping, a skill folder for each name in the four skill lists, and the file of each `rerun` script. It uses the same reader as a host and checks script access across all kits. Each pack is also checked alone, because a product can choose just one. Only `never` may name a skill of another pack.

It also checks relative Markdown links starting with `./` or `../` in skill pages and explicit principle names, and flags links to skills the same kit never provides. References in ordinary prose can be missed.

## What a change reaches

A change to a shared skill such as `principle-prove-it-works` affects every kit that offers it. Trace links back to each calling skill, then check the manifests, pages outside `skills/` and related test scripts. Treat a placeholder such as `../<name>/SKILL.md` as a possible link to every skill. If you cannot identify the readers of a changed file, recheck every skill and kit.

## What a step can open

Start with the entry skills and the skills already opened for this step. Check which linked skills the kit offers, which available skills remain unlisted and which links lead to withheld skills. Compare the descriptions and available procedures with the actual worker package.

## Results to run again

A result of a check stands only while what it was run on is the same. Write down each result with the skills and kinds of work it was run on, and the conditions it was run under:

```json
[{"check": "a restart that fails its health check is rolled back", "passed": true,
  "skills": ["operations-change"], "kits": ["operations"],
  "conditions": {"permission to restart": "granted"}}]
```

Keep the results with the host version and a digest covering each library file's contents and executable status. Compare the current conditions with the recorded ones before reusing evidence.

| What differs | Results to run again |
| --- | --- |
| A library file | Those whose skills or kinds of work the change reaches |
| A condition's value, or it is not given now | Those run under it |
| A condition no result names, the host's version, or a file whose readers cannot be told | All |
| The result did not pass, a stopped one included | That one |
| The result names no skill and no kind of work, and the library changed | That one |
| An `other` result lists no skills, and a skill changed | That one, since extra skills can be requested |

Use the checkout that built the host. For runs outside a kit (`other`), list every extra skill used by the check. Keep secrets out of the recorded conditions.
