# Themis

Themis was called Larnax until [Brand v1.2](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names). Code and stored records keep `larnax`.

> [Psyche modules](../../docs/development/modules.md)

See the [Themis guide](LIBRARY-GUIDE.md) ([한국어](LIBRARY-GUIDE.ko.md)) to decide what to add, combine, or test.

## Standalone library

[`psys-method`](src/lib.rs) selects methods without a model or an application dependency. Start with one `Library` per agent and authorized scope. `Library::default()` is empty. `Library::new` takes its reviewed release from the [packs](#packs) a product chose. The host supplies any additional user or team packages. It controls file access, runs tests and tools, records the selected name, layer and hash with the run, and decides completion.

- [`Package::index`](src/package.rs) reads only the header of `SKILL.md` (or `skill.md` if absent). Give `Asset::deferred` a digest from the host manifest and a reader for that exact version. The catalog exposes only names and descriptions. The host can call `locate` for the layer, folder and filename. Selection reads the procedure. A resource opens on request and fails if its contents changed.
- User, team, official and agent methods share that format. This is also their priority. User overrides always win and learning cannot shadow a release. A second normalized name in one published layer is an error.
- `Package::draft` freezes a candidate for testing. The host submits case results for its hash and domain through `Library::review`. Keep the results and replay them when restoring the library. Failures become required regression cases. `withdraw` rolls back that domain only. A permanent handoff exports just the requested agent files for independent review by the next owner.
- A [kit](src/kit.rs) assembles a pinned skill with a scenario in the same domain, advice, tools and required checks. Only failed or missing requirements create blockers. Evidence must match the scenario and kit.

Use [`format`](src/format/mod.rs) to read a kit manifest or scenario supplied by the host. The readers check declarations without opening files, approving actions or executing scripts.

Run `cargo nextest run --locked -p psys-method` for the library tests. `tests/shipped.rs` checks the skills, kits and scenarios of every official pack.

## Packs

The engine carries no skill, kit or scenario. A [`Pack`](src/pack.rs) brings all three as plain data compiled into the program. A product names the packs it wants under [`packs:`](../contract/README.md#packs-of-methods), and its core hands the ones it was built with to `Packs::choose`.

| Pack | For |
| --- | --- |
| [`coding`](../packs/psys-pack-coding/README.md) | Building, checking and running software |
| [`general`](../packs/psys-pack-general/README.md) | Research, screens, media and everyday comparisons |

- Without a pack the catalog, the kits and the scenarios are empty, and the conversation works as before.
- An unknown pack is refused by name. So is a skill, kit or scenario that two chosen packs both carry.
- Choosing a pack or opening a kit grants no tool and changes no approval. The core alone decides what needs one.
- The parts that sort a request, [`workflows/`](workflows/), stay in the engine, because every pack refers to them.
- Any crate can offer a pack of its own in the same form.

## Opening a session or worker

The host supplies a [registration](src/start.rs), declared capabilities and
available tool names to `Registration::pin`. For conversations and goals it
combines the portable criteria marked by `goal` in one method and one target.
A worker uses one kit instead. The code and operations kits of the coding pack
and the research and browser kits of the general pack provide portable instructions in `working.md`. A host can also supply
its own kit. Store the selected text in the opening and reuse it on replay.

Call `Library::on_request` only for a person's explicit request. It also opens
the further skills of the chosen packs, which stay outside the catalog and need
no files on disk. `Library::offered` lists all of them for a person.

The [coding pack](../packs/psys-pack-coding/README.md) brings these:

- The doors in [`Door`](../types/src/door.rs): [dw](../packs/psys-pack-coding/skills/dw/SKILL.md) finds out,
  [du](../packs/psys-pack-coding/skills/du/SKILL.md) firms up a request, [dg](../packs/psys-pack-coding/skills/dg/SKILL.md) finishes
  agreed work and [dc](../packs/psys-pack-coding/skills/dc/SKILL.md) fact-checks a result. A host can map
  each to a command and a permission mode. Their old names `fw`, `fu`, `fg` and
  `fc` open the same pages, and a user or team skill of either name replaces one.
- [devkit](../packs/psys-pack-coding/skills/devkit/SKILL.md) indexes the playbooks. `Pinned::resource`
  opens one by name, such as [bug-fix](../packs/psys-pack-coding/skills/follow-playbook/playbooks/bug-fix.md).
- Shorter pages for one job each, such as `cook`, `verdict` and `redteam`.
- `arena`, `interrogate` and `swarm`, checked against the
  [code manifest](../packs/psys-pack-coding/kits/code/manifest.yaml), and `design-dialogue`, checked
  against the [design map kit](../packs/psys-pack-coding/kits/design-map/manifest.yaml).

A user or team skill replaces a pack's skill of its name.
Append the requested revision to the turn history after the opening.

## Several kinds of work in one agent

[`compose::Kits`](src/compose.rs) reads the kits an agent declares, from a chosen pack or its own, and refuses an unknown one by name. There is no separate profile: a kit's [`context`](KITS.md#the-manifest) holds its description, opening, tools and tiers.

| Where the work happens | What it gets |
| --- | --- |
| The opening | `contents`, one line for each kit. An agent with a single kind of work gets none |
| The running conversation | `WorkKit::guidance`, added at the end when the model opens the kit. It covers the current task only |
| A dedicated run | `WorkKit::run`, every page, with the kit's tools and effort hint |

The model chooses. No call sorts a message before the answer, and no tool depends on an open kit.

## Steps of a method

A skill folder may hold a `steps.yaml`. `Pinned::steps` reads it with the method, so the hash of the pin covers it too. A method without the file has no steps.

```yaml
steps:
  - id: research
    task: List the prices
    gives:
      - name: prices
        fields: [item, source]   # filled in, in each row
  - id: proofread
    task: Look for typing errors
    needs: [research]
    done_when: ["No typing errors are left"]
    optional: true
```

A step is required unless it says `optional: true`. It needs only steps above it and names an output or a `done_when` line, since nothing else could prove it. One with `outward: true` also names a `(receipt)` line. A fault is reported with the ID of its step. Themis defines and checks this form. [Daedalus](../harness/README.md) decides whether the next step may start, and the core accepts the work.

## Scenario Studio

[`studio`](src/studio/mod.rs) keeps the scenarios a person makes in conversation: steps without code, what each one waits for, limits if the person wants any, and what proves the end. A product shows them and saves each `Kept` as a row. The studio starts empty and runs nothing.

| Need | Call |
| --- | --- |
| Keep a new scenario, or make one from a run that was accepted | `draft`, `from_run` |
| Name everything to correct: a cycle, a missing end, a connection, tool or pack that is not there | `validate` |
| Show what it would do. Only steps that read or think reach the host's `Probe` | `dry_run` |
| Turn on the version that was tried, replace it, turn it off | `activate`, `revise`, `retire` |
| Record that a person agreed to the recipients and content of a regular delivery or a promised report | `agree`, `take_back` |
| Pin the version to run when the clock fires | `begin` |
| Ask before each act whether it can go ahead | `clear` |

- **Turning a scenario on approves nothing** ([0002](../../docs/decisions/0002-approve-the-exact-act.md)). Each act follows the product's own rule for its tool, and the studio adds none.
- Where the product asks before a tool sends, an agreed delivery goes out without a question. Another recipient or other content returns `NeedsApproval`. So does a changed schedule, or a change to the delivery or to a step before it. Where the product asks nothing, an agreement adds no question.
- The host says what each tool does. The studio hands a probe no tool that writes, sends or acts.
- A revision waits until it is tried and turned on. The version that is on keeps running until then.
- A scenario has as many steps as it needs. A limit of zero, or one left out, is no limit. A core asks `Limits::reached` whether a run has come to one.
- The core runs the steps, enforces the limits the person set and keeps the clock. [One test](../second-core/tests/studio.rs) joins it with the shared clock, the delivery ledger and Daedalus.

## Design map

[`design_map`](src/design_map/mod.rs) reads the `.design-map/` folder of any repository: cards with acceptance criteria, a decision feed and evidence. The host implements `Checkout` to choose which files it may read. `DesignMap::load` returns only a map that passes every check, and each edit returns a new checked map for the host to review and write.

| Need | Call |
| --- | --- |
| Print a card for a person or an implementer | `brief` with `Format::Issue` or `Format::Agent` |
| Render the committed summary | `summary` |
| Show the state in a terminal, or tell an agent what the map asks of it | `overview`, `guide` |
| Record a settled point or an open gate in the feed and on its cards | `record`, then save in the order of `writes` |
| Draft an issue, then note its number. An open gate refuses both | `issue`, `link_issue` |
| Turn a card's `done_when` lines into [kit checks](src/kit.rs), then mark it verified from the evidence | `checks`, `verify` |

[Psyche Core](../../apps/psyche-core/README.md#work-from-a-design-map) offers these as `/map` commands. The `psyche-design-map` program does the same for one checkout, except `verify`, which needs the evidence of a run. It needs no model or network. With Git installed, `check` also looks up the commits and tests that verified cards name:

```sh
cargo run -p psys-method --bin psyche-design-map -- check
cargo run -p psys-method --bin psyche-design-map -- brief <id> --agent
```

Each `done_when` line says how it is proved. A mechanism line ends in `(test)` or `(file)`, and at least one ends in `(test)`. A pillar line may also end in `(check)`. `verify` takes a `(file)` line only with the bytes of that file and any other line only with a passed judgment.

The format and output follow the [`t3-daedalus`](https://github.com/thisisjun786/t3-daedalus) toolkit at `t3-daedalus@242f7bd9357c47bd04815b42732d51c8a53b08a0` (v0.2.2). [`tests/design_map/`](tests/design_map/) holds a map from an unrelated product with that toolkit's recorded output and refusals. These points are stricter:

- A `proof` is checked in full on every card that has one. It may not report a failed check or name a commit that does not exist.
- A verified or started card names at least one issue.
- In a `(test)` line of a verified card, a snake_case name at the end must be a test in the code, and any other must appear there.
- Briefs and summaries come only from a map that passes.

A host looks up commits and code through `has_commit` and `has_code` of `Checkout`. One that cannot tell leaves them out, and nothing is refused on a guess.
 [CI](../../docs/development/ci.md#design-map) uses the native binary and local workflows. The web viewer and project hub remain optional toolkit features.

## Files for hosts

These files describe how a host can route requests and prepare worker runs. The packs compile in only what a conversation can open, and no crate loads this whole catalog or provide an application server. Review changes to shared workflows and kits through a pull request. Keep release files immutable at runtime and store private settings separately. Review third-party kits and obtain the owner's approval before installing them in an isolated environment.

| Path | Contents |
| --- | --- |
| [Lachesis shared rules](../behavior/shared.md) | The host supplies product instructions. Shared rules take precedence over conflicting workflows and kits. |
| [`workflows/index.yaml`](workflows/index.yaml), [`workflows/how/`](workflows/how/), [`workflows/what/`](workflows/what/) | Routing keys, labels and playbook parts. Combine a method with an optional target. The `goal:` field selects planning and verification criteria. |
| Skills: [coding](../packs/psys-pack-coding/skills/), [general](../packs/psys-pack-general/skills/) | Each skill has a `SKILL.md` and can include scripts and references. Sibling links use `../<name>/SKILL.md`. The thinking skills translate into `crates/method/workflows/`. |
| Kits: [coding](../packs/psys-pack-coding/kits/), [general](../packs/psys-pack-general/kits/) | One folder per kind of work, holding the kit's manifest and sample config ([format](KITS.md)). A kit's skills and code stay among the skills of the same pack. |
| [Reviews](../packs/psys-pack-general/reviews/) | One record for each action on an outside service: its source, licence, terms, recipients and why it is on or off ([format](../packs/psys-pack-general/reviews/README.md)). |
| [Scenarios](../packs/psys-pack-general/scenarios/) | One file per official scenario and the list of retired IDs ([format](SCENARIOS.md)). |
| [`NOTICES.md`](NOTICES.md), and one in each pack | Pinned upstream commits and full MIT notices. |

## Scenario review

The [scenario definitions](SCENARIOS.md) reference playbooks and work kits by key. Resolve each scenario by stable ID and keep procedures, scripts and secrets outside it. Give base rules and host permission checks precedence. The examples below are candidates for review. They do not indicate installed integrations.

A scenario names an outcome and refers to capabilities the host can resolve. Keep the definition separate from run inputs, credentials, schedules, approvals, and results. Personal combinations belong in owner storage. Reuse the definition across host interfaces. Validate each step against the available actions and their input and output constraints. Reject unknown actions, incompatible inputs, and attempts to supply executable instructions. If access is revoked, stop the affected step even on a pinned run.

An official entry needs a stable ID, a name in the person's language, input constraints, required connections, supported effects, and a result example. Before a run, show which steps the host can perform, which connections it needs, and where the person takes over; selecting a title opens details only, and the person enters only the values for this run. Request routing pairs a target with a method. The target supplies completion criteria and the method supplies the procedure. A method can stand alone when no target applies. In this workflow, dispatch a worker with a kit only from a goal. Reuse the same parts across scenarios.

| Example | Inputs for this run | Supported steps and evidence in this example |
|---|---|---|
| Book a train on Korail | Stations, date, departure window | Show scheduled KTX trains and the timetable's effective dates. After the person picks a train, offer to open Korail's official booking page. Opening it confirms only the handoff. Check live service, seats, fare, and booking on Korail. |
| Check pickup stock | Store and product | Show the pickup quantity and when it was checked. The lookup places no order and reserves no stock. |
| Compare contract revisions | Two documents and the clauses to review | Return differences with references to both originals. Leave both intact and send nothing. |

### Evidence for each service

Review one action at a time. Include the following evidence in the pull request that adds or changes it, and keep it as a [service review](../packs/psys-pack-general/reviews/README.md).

1. Pin the source, revision, skill path, and dependency versions. Check the license, required notices, service terms, and permitted access. Record who will maintain each step. Never install or update upstream skills at runtime.
2. List each recipient, including any proxy, and the fields it receives. Check retention, redaction, agent access, allowed destinations, charges, and the approval floor. Treat service responses as external data. Keep credentials outside the definition. Refuse undeclared transfers.
3. Test with synthetic inputs and controlled responses. Cover success, empty results, expired data, revoked access, timeouts, and changed response formats. Show what was sent and prove that no extra action ran. Keep the action disabled until the permitted service path and its results are verified.
4. Compare the previous release with the proposed one. Reject broken references or effects beyond the reviewed capability. Check that an active run keeps its definition and versions across an upgrade. Recheck a pending submission if its definition changed.

### Everyday examples from K-Skill

The following links pin each candidate to [one source revision](https://github.com/NomaDamas/k-skill/tree/4e3bb066c8bce18d88e414d8606b8b24077e172d). The repository defaults to [MIT](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/LICENSE). The [proxy](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/packages/k-skill-proxy/LICENSE) and [dashboard](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/infra/k-skill-proxy-dashboard/LICENSE) use the GNU Affero General Public License v3.0 only. Review those components separately from the client procedures. A service can use a different approved connection.

| Intent and source | Candidate step | Limit to test |
|---|---|---|
| [Book a train on Korail](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/railway-timetable.md) | Filter Korail's published KTX workbook by stations, date, and time. | Scheduled service only. Test the handoff to Korail separately. |
| [Check subway arrivals](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/seoul-subway-arrival.md) | Show direction, estimated arrival, and observation time. | The default hosted proxy receives the station name. Verify the recipient before sending it. Never show a stale estimate as live. |
| [Compare express buses](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/express-bus-booking.md) | Compare departures and quoted fares between terminals. | Exclude the upstream seat hold and payment flow. |
| [Check Daiso pickup stock](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/daiso-product-search.md) | Check one product at one store. | Keep online stock separate. Do not place an order or reserve pickup. |
| [Track a parcel](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/delivery-tracking.md) | Send a valid tracking number only to the selected carrier and return its latest event. | Keep the number out of examples and logs. Distinguish an unknown parcel from a carrier outage. |
| [Compare flights](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/flight-ticket-search.md) | Compare observed fares by date and link to search results. | A search link guarantees neither a fare nor a ticket. |

### Korail acceptance example

Review timetable lookup and booking separately. The [timetable kit](../packs/psys-pack-general/kits/timetable/manifest.yaml) holds the lookup. It is unavailable until KORAIL's permission is confirmed ([review](../packs/psys-pack-general/reviews/korail-timetable.md)). Booking stays disabled pending separate approval.

Use a synthetic workbook with two Seoul to Busan trains departing at 08:10 and 10:20 on a covered date. A request for departures between 08:00 and 09:00 returns only the first train, with the source and effective dates. A valid empty window, an uncovered date, and an unreadable workbook produce three distinct results. None establishes a cancellation, delay, fare, or seat count.

After the person chooses the train, open the verified official booking page only on request. If it cannot accept the selection, show what to re-enter. A blocked launch keeps the inputs. Returning from the page leaves the booking status unknown. Assert zero logins, holds, waitlist requests, reservations, payments, cancellations, and automatic repeat searches by the host.

Before requesting approval to book, verify that the integration permits reservations and confirm the train, passengers, seats, fare, and payment deadline. If the fare or train changes, present the new terms for a fresh decision. If a response is lost, check the original transaction before any retry. Keep an unknown result unresolved. Require distinct service evidence for reservation, payment, issuance, cancellation, and refund.

## Host integration checklist

- **Reports.** Reserve [the Korean report guide](../packs/psys-pack-general/skills/report-document/) for report documents. Keep it out of general chat, cards and worker kits.
- **Worker runs.** Select a [manifest](KITS.md) by task kind. Use the kit's skill lists for workers, independently of conversation visibility and `disable-model-invocation`. Treat subagent findings as data. The host enforces limits and decides completion.
- **Code.** Apply the [code kit](../packs/psys-pack-coding/kits/code/) exclusions. Include `on_request` skills only when named and omit `never` skills. Place the adapter after `follow-playbook` and give it precedence.
- **Browser and computer.** For [browser work](../packs/psys-pack-general/kits/browser/), include both browser and computer methods followed by the adapter. Keep code-kit instructions separate. Store accounts, sites, limits and browser profile selection with the host.
- **Questions and actions.** Ask the owner for clarification in conversation. Block worker runs on unresolved questions or missing approvals.
- **Format and links.** A skill that a conversation can see also needs `session-note`: its line in the conversation's skills list, at most 100 characters, saying when to use it, with a short Korean cue. Quote YAML `description` and `session-note`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
