# Harness

`psys-harness` is **Daedalus**, the module of Pieria that keeps track of work in
several steps. It says which step is next, what would prove it and whether a
goal can be accepted. The core accepts it, and nothing here closes a goal
([0003](../../docs/decisions/0003-core-proves-completion.md)).

It runs nothing, reads no clock and calls no model. The core starts the
workers, reads their files and looks for receipts. Daedalus and Themis never
import each other. The core takes a method from Themis and passes it on.

| Part | What it does |
| --- | --- |
| [`Route`](../outlets/src/envelope/route.rs) | Four doors (`dw`, `du`, `dg`, `dc`), seven targets and nine methods. The older names of the doors are still read |
| [`Envelope`](../outlets/src/envelope.rs) | The goal, the scope, the evidence it owes and when to stop. A piece of the work never reaches further than the whole |
| [`Ledger`](src/ledger.rs) | The only state machine for steps. Its state comes from its events alone |
| [`Reports`, `Outcome`](src/evidence.rs) | What a step tells when it ends, and what that is worth |
| [`Slice`](src/slice.rs) | What one worker gets: its piece, its inputs by name and digest, one kit and at most two skills |
| [`Book`](src/book.rs) | Saves a ledger in the core's own commit seat, so another session or computer can go on |

Routes, envelopes and the shape of a [step and its outputs](../outlets/src/envelope/step.rs)
live in `psys-outlets`, so that Themis and a core can use them without this
package. They are exported here as well.

A method can bring its steps: [`Pinned::steps`](../method/README.md#steps-of-a-method)
reads and checks them, and the core puts them into a `Plan`. The cards of a goal
come from `DesignMap::cards`, which names every card that is not on the map.
`Ledger::board` shows each card with the state that the map has at that moment.
[`goal.rs`](../second-core/tests/goal.rs) joins all three.

## Run a goal

```rust
use psys_harness::{Ending, Envelope, Ledger, Method, Plan, Reports, Route, Slot, Step, Target};

let plan = Plan {
    envelope: Envelope::new(
        Route::method(Method::Write, Some(Target::Document)),
        "Tell the harbour what the repairs cost",
    ),
    cards: vec![],
    steps: vec![
        Step::new("prices", "List the prices").gives(Slot::form("prices", &["item", "source"])),
        Step::new("letter", "Write the letter")
            .needs(&["prices"])
            .gives(Slot::file("letter")),
    ],
};
let mut ledger = Ledger::new(plan)?;
assert_eq!(ledger.ready(), ["prices"]);

// The worker forgot a source. The step fails by the name of the field.
let attempt = ledger.start("prices", |_| None)?.attempt;
let form = Slot::form("prices", &["item", "source"]);
let handed = vec![form.inspect(br#"[{"item": "rope", "source": ""}]"#)];
ledger.end("prices", attempt, Ending::Done, Reports { handed, ..Reports::default() })?;
assert!(ledger.ready().is_empty());

// The next attempt is told what was wrong.
ledger.again("prices")?;
let attempt = ledger.start("prices", |_| None)?.attempt;
let handed = vec![form.inspect(br#"[{"item": "rope", "source": "list 7"}]"#)];
ledger.end("prices", attempt, Ending::Done, Reports { handed, ..Reports::default() })?;
assert_eq!(ledger.ready(), ["letter"]);
assert!(!ledger.standing().can_be_accepted());
# Ok::<(), psys_harness::Refusal>(())
```

## What always holds

- **Evidence moves a step.** The host reads the files itself. The worker's own
  words are kept and count for nothing. A test does not stand in for a file, nor
  a file for a receipt. `Criterion::file` and `Criterion::tested` record the kind of
  evidence that was there, whatever the line asks for.
- **Form and content are separate.** A missing field is a `Gap`. A well-formed
  result that fails its check is `NotMet`.
- **A skipped step stays visible.** It keeps its reason and never reads as
  passed. One reported as done that left nothing behind shows as skipped. Only a
  step that the method calls optional lets the next one go on, once the steps it
  needed itself have passed, and a plan whose goal
  or card rests on such a step alone is refused.
- **Changed input counts.** A result made from something that has changed since
  is made again. An act that already went out is not. It shows as `Outdated`.
- **An outward act without a receipt is unknown.** Look for it and call
  `settle`. Nothing repeats it before
  ([0004](../../docs/decisions/0004-check-before-retry.md)).
- **A stop waits.** The work has stopped once every running step has ended.
- **A late answer is refused.** Each start has an attempt number.

Ordinary work that finishes its steps is never asked anything extra.

## Doors

| Door | Opens with | Can be widened to |
| --- | --- | --- |
| `dw` find out | `Look`: read and search | `Probe`, to find a cause |
| `du` decide | `Look` | |
| `dc` check | `Probe`: run and change things in a disposable copy | |
| `dg` do | `Act`: the door adds no limit | |

`Reach::place` says where a tool call may run. The host sorts its tools and
provides the copy. The gate of [`psys-kit`](../kit/src/hands.rs) asks it for
every call, so in Psyche Core a door that looks runs reads and searches and
nothing else. Through `dc` it gives a child that changes things a
[disposable copy](../kit/src/copies.rs) of the folder. `dg` adds no question to
ordinary work.

A conversation has no ledger, and its children still get a piece each:
`Slice::of` cuts one from an envelope and refuses what reaches further.
[Psyche Core](../../apps/psyche-core/README.md#open-a-goal) does so for every
child, and for a step that runs it sends the slice of the ledger. `Slice::with`
adds the kit that the conversation opened and the pages that `Step::skills` names.

## Design map

[`design_map`](src/design_map/mod.rs) reads the `.design-map/` folder of any repository: cards with acceptance criteria, a decision feed and evidence. The host implements `Checkout` to choose which files it may read. `DesignMap::load` returns only a map that passes every check, and each edit returns a new checked map for the host to review and write.

| Need | Call |
| --- | --- |
| Print a card for a person or an implementer | `brief` with `Format::Issue` or `Format::Agent` |
| Render the committed summary | `summary` |
| Show the state in a terminal, or tell an agent what the map asks of it | `overview`, `guide` |
| Record a settled point or an open gate in the feed and on its cards | `record`, then save in the order of `writes` |
| Draft an issue, then note its number. An open gate refuses both | `issue`, `link_issue` |
| Read what a card's `done_when` lines ask for, then mark it verified from what a ledger proved | `checks`, `verify` |

[Psyche Core](../../apps/psyche-core/README.md#work-from-a-design-map) offers these as `/map` commands. The `psyche-design-map` program does the same for one checkout, except `verify`, which needs the ledger of a goal. It needs no model or network. With Git installed, `check` also looks up the commits and tests that verified cards name:

```sh
cargo run -p psys-harness --bin psyche-design-map -- check
cargo run -p psys-harness --bin psyche-design-map -- brief <id> --agent
```

Each `done_when` line says how it is proved. A mechanism line ends in `(test)` or `(file)`, and at least one ends in `(test)`. A pillar line may also end in `(check)`. `verify` takes the `CardView` of a ledger that proved every line the card has now, each with its own kind of evidence.

The format and output follow the [`t3-daedalus`](https://github.com/thisisjun786/t3-daedalus) toolkit at `t3-daedalus@242f7bd9357c47bd04815b42732d51c8a53b08a0` (v0.2.2). [`tests/design_map/`](tests/design_map/) holds a map from an unrelated product with that toolkit's recorded output and refusals. These points are stricter:

- A `proof` is checked in full on every card that has one. It may not report a failed check or name a commit that does not exist.
- A verified or started card names at least one issue.
- In a `(test)` line of a verified card, a snake_case name at the end must be a test in the code, and any other must appear there.
- Briefs and summaries come only from a map that passes.

A host looks up commits and code through `has_commit` and `has_code` of `Checkout`. One that cannot tell leaves them out, and nothing is refused on a guess.

[CI](../../docs/development/ci.md#design-map) uses the native binary and local workflows. The web viewer and project hub remain optional toolkit features.

## Keep it

`Book` commits each change under the engine name `daedalus` and the kind
`step-event`, so the seat has to allow those. Save first, then act. When two
drivers go on from the same place, one of them gets `Moved` and opens the book
again. After a restart call `recover` once, and only when no earlier driver can
still be alive. `Book::works` lists what an owner has open, and
`Ledger::assignment` tells a new session what a running step was started with.

To close a goal, take `Book::hold` first. Nobody changes the ledger while the core
saves how the goal ended, and nobody can after `Hold::end`.

[`psys-second-core`](../second-core/tests/voyage.rs) kills its process in the
third step and goes on. Psyche Core uses the same machine for the
[goals of a project](../../apps/psyche-core/README.md#open-a-goal), and for
[local file work](../../apps/psyche-core/README.md#run-independent-reviews-on-one-computer),
with its own records.

```sh
cargo test --locked -p psys-harness
```
