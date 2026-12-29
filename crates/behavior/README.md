# Pieria

`psyche-behavior` compiles a product's agent definition and selects evidence for a turn. It supplies two independent Plugs, each for a different Icarus Outlet. The host owns the session, tools, record and model.

```rust
use psyche_behavior::Definition;

let definition = Definition {
    product: "Harbor Desk",
    name: "Dr. Kim",
    voice: "Address the reader as Skipper.",
    duties: "Check departures.",
    method: "Consult `tides` before suggesting a route.",
    needs: &["tides"],
    rules: "Report local times.",
};
let instructions = definition.compile(&["tides"])?;
assert!(instructions.contains(definition.method));
assert!(definition.compile(&[]).is_err());
# Ok::<(), psyche_behavior::Invalid>(())
```

Supply trusted configuration at session creation. `product` and `name` are display names of 1–64 Unicode characters. Start and end each with a letter or digit. Inside a name, you can also use single spaces, dots, straight or curly apostrophes, hyphens and underscores. For example, `Harbor Desk`, `Dr. Kim`, `O'Connor` and `김 하늘` are valid. Repeated spaces, line breaks, control characters, backticks and markup are rejected.

Voice, duties and method require nonblank text. The combined limit is 128 KiB of UTF-8, including rules, specialist text and required tool names.

List required tools in `needs` or use `&[]` when none are required. Pass the actual session inventory to `compile` or `Behavior::new`. A missing tool prevents opening the session. Backticks are ordinary text. A branch name like `main` has no effect on tool selection. For a method mentioning `send_mail(to, text)`, declare `needs: &["send_mail"]` if the tool is required. The list adds no instruction bytes.

The [common rules](shared.md) always come first for an agent that works. A character or companion that only talks can use `Conduct::Conversation` with `Definition::compile_as` or `Behavior::with_conduct`. Its instructions open with a [short floor](conversation.md) about speaking in character, stated limits, outside content, corrections, permissions and secrets, so its own voice leads. It may leave out its name, duties and method. Choose the conduct from what the product declares, never from a conversation.

A `name` that describes somebody, such as `29-year-old baker`, is written as `Your character: …` or `Your role: …` instead of `You are …`. A named agent that works reads `You are Mara, a Harbor Desk agent.` One that only talks reads `You are Mara.`

Pass a trusted procedure or worker kit selected by the host to `Definition::compile_with_specialist(tools, specialist)` or `Behavior::with_specialist(owner, definition, tools, specialist)`. It follows the common rules, ahead of product rules and agent identity. The ordinary constructors omit this section. Each product chooses when to reply and how to corroborate outside claims.

A single legacy `{{shared}}` marker in product rules now separates two product sections. It cannot move or duplicate the common rules. Repeated markers are rejected.

| Plug | Input | Result | Missing or late |
| --- | --- | --- | --- |
| `Behavior::new(owner, definition, tools)` on `session.instructions` | Owner and session at creation | All stable text in `fixed`, empty `session` | Host refuses to start after 5 seconds |
| `Behavior::for_session` on `session.instructions` | One owner and session | Product and role in `fixed`, session constants in `session` | Host refuses to start after 5 seconds |
| `Context::new(owner, notes)` on `words.heard` | Owner, session, new words and call context | Snapshot notes with visibility and source revisions after those words | Host proceeds without notes after 1.5 seconds |

The host binds the display identifiers to an owner. Both Plugs reject other owners and cancelled or expired calls. The host enforces deadlines, discards late or cancelled answers and records failures. Keep the snapshot callback short. Its combined text limit is 16,000 characters. Keep dates and news in dynamic notes. A failure discards the entire answer.

Give `Behavior::for_session` the actual opening inventory. It removes explicitly denied tools before checking requirements and sorts the remainder by name. Only the core can authorize a call or commit a handoff.

Record the answers before sending. Replay recorded instructions and notes on resume and retry. Changed definitions apply at the next creation. Removing a Plug stops future contributions and leaves earlier bytes intact.

## Select evidence before recording

At the [session Outlet](../runtime/src/host/session.rs), opt in with `place_with(id, &assembler, &restore)`. Plain `place` keeps the original whole-answer behavior.

* Set `Assembler::window` to the model limit. Supply a monotone input meter that counts the complete request, including tool schemas and provider framing. Pieria reserves `max_output` separately. The replay already includes the latest words.
* Use `allows` to check each source revision for **all** recipients. A model-only note leaves an authorized public copy eligible for selection.
* Use `classify` to map trusted product, recall, event and reviewed method metadata to `Evidence`. Return `None` for stale corrections, closed duties or untrusted offers. For retained summary notes, the Plug name is empty. Identify their corrections from trusted source revisions. Keep exact quote ranges relative to the original `Note.from` order. Set `collected` if the collector already leaves out what the request shows. Otherwise an optional note that cites the same source as another counts as a paraphrase and is dropped. The selector keeps notes intact, reserves current corrections and accepted obligations, then takes the highest ranked optional prefix that fits.
* Give each session writer exclusive use of its collector. The host's `restore` callback receives the session key and surviving recorded notes. For Moirai, filter to its opening and heard Plug names and call `Engine::restore` with those notes. This replaces the collector's working view before and after collection and again after a successful append. Only the journal establishes delivery.

Send only after `Placement::Recorded` and the usual source checks in `history::prepare`. For `NeedsCompaction`, shorten history and retry the pending ID. For `UnavailableHistory`, rebuild for the audience before retrying. Reopen an uncertain write and consult the journal before repeating placement.

## Select an action and apply corrections

Answer a direct question without a judgment. The main model gets the persona, corrections, commitments and selected notes, and decides how to reply. A judge ahead of it would add latency, a second call and needless silence. Three paths ask one: outreach timing (`advice::speak_first`), joining a group chat (`advice::Turn`) and generalizing a correction (`adaptation::Core::generalize`).

Where several people talk and nobody addressed the agent, give `advice::Turn::decide` the current visible evidence, the core's verified skills and registered delegates, and its quiet preference. A single judgment batch checks response type, willingness and evidence. Abstention produces silence. Cancellation, a stale scope or an outage stops the decision. A proposal carries no execution authority.

For a message nobody is waiting for, such as a check-in, call `advice::speak_first`. The message is already written, so the judge only chooses between sending it and silence, and separately says whether the person wants the interruption. Both must clearly agree. The person asked for the message, asks for help, is stuck or about to make a mistake, or has an unfinished task and visibly lacks the very thing the message offers. Looking up how to do something, gathering or comparing material and an open part show such a lack, even without a difficulty. Being relevant and useful is not enough: somebody who has only opened something, is carrying out a step they know, or has finished is left alone. A request for quiet, help that was turned down or is no longer needed, a meeting, concentration, sleep, small talk, repetition, unrelated messages and mere comments on what they are doing call for silence, even if the help is good. Apply the person's request for quiet before asking.

To choose from several notes, skills or delegates, pass `advice::Materials` to `advice::Turn::advise`. It sends at most three batches, each depending on answers from the one before:

1. Check whether a response is welcome. Score each passage for relevance, ask separately whether it supports the turn, and score skill and delegate summaries.
2. Read the top three skills and delegates in detail against the selected passages. Check that the evidence is sufficient, and ask separately whether none of the skills is needed.
3. Choose one of the five actions, naming only targets that passed inspection.

Without a clear need, no skill is proposed even if the final choice favors one. That choice becomes `Silence` with `Reason::Unavailable`. Late, missing or uncertain answers drop the candidate or end in silence. `Advice::evidence` ranks the selected passage IDs. Keep the host's ranking for IDs in `Advice::unjudged`. Each list is limited to the first `CANDIDATE_LIMIT` entries. The outlet may split a batch, so set one deadline in the scope for the whole call. Record the product's own baseline beside the advice, and use it for comparison before automating anything.

For each case, including after resume, rebuild `adaptation::Core` from current decisions and direct source revisions. Resolve each original case only if the full target audience can still use that revision. Only methods can cross recipients, with separate approvals for both audiences. A conflict or withdrawal suspends the rule. Set the repetition threshold in the host.

After a correction repeats, the host can call `Core::generalize`. It asks whether it holds for other cases and compares it with every other current correction visible to that audience. `Verdict::Supported` lets the host submit the rule for review. A recorded or judged conflict always gives `Verdict::Conflict`, and doubt gives `Verdict::Hold`. The verdict never changes `Core::evaluate`. On a judged conflict, ask the person and record `Status::Conflict` in the core to suspend the rule.

Pass the worker only the result of `worker_input` for that worker's grant. Keep the owner's voice and private material outside the worker request. Pieria holds no mood of its own. Emotion belongs to Moirai.

## Read a request for quiet or a lasting correction

`speech::intent` recognizes a direct request in English or Korean to stop contact or not to disturb, without a model. It returns `Unclear` for quotations, questions, reported speech and requests about someone else. `Unclear` is neither a stop nor a welcome reply. `speech::correction` recognizes a lasting change the person asks for, as in "From now on, use commas" or "앞으로 이모지는 빼줬으면 해". The host decides what follows and keeps the record.

```rust
use psyche_behavior::speech::{Intent, correction, intent};

assert_eq!(intent("당분간 연락하지 말아줘"), Intent::Stop);
assert_eq!(intent("Don't bother me"), Intent::Quiet);
assert_eq!(intent("고객한테 연락하지 마"), Intent::Unclear);
assert!(correction("앞으로 가격은 쉼표를 넣어서 써줘"));
```

## Ask about one open decision

`decision::question` picks at most one decision to ask about: the one whose review date is oldest within the reader's owner, seat and project. It is a pure function. It records nothing, sends nothing and never mentions what it left out.

```rust
use psyche_behavior::decision::{Choice, Entry, Reader, question};
use psyche_outlets::{Owner, outlets::SourceRef};

let owner = Owner::new("harbor", "account", "agent").unwrap();
let reader = Reader { owner: &owner, seat: "desk", project: "shop" };
let entries = [Entry {
    owner: &owner,
    seat: "desk",
    project: "shop",
    source: SourceRef { id: "line-7".into(), revision: 1 },
    text: "Which payment provider do we use?",
    review_due_at: 1_700_000_000_000,
}];
let asked = question(reader, &entries, |source| source.id == "line-7").unwrap();
assert_eq!(asked.options, [Choice::Confirm, Choice::KeepDeferred, Choice::Discard]);
```

Pieria does not depend on Moirai. A trusted host that links both connects them:

1. Authenticate the session and build `Reader` from it, never from model text or request fields.
2. Read the stored decisions under the database's row-level security. Drop withdrawn sources.
3. Keep those where `psyche_cognition::mind::decision::Decision::eligible(now, exempt)` is true. `exempt` marks a pinned or permanent record. Pieria cannot check this again.
4. Build one `Entry` for each. `review_due_at` is `Decision::review_due_at().0`, in milliseconds since 1970. Copy the owner, seat and project from the stored row, never from the reader.
5. Call `question`. `allows` must confirm that everyone who will see the question can read that exact, current source revision.
6. Show `text` and the three options, and keep `source` with the pending question. Treat the text as data. If a note carries it to the model instead, set `Note.from` to that source so that a withdrawal removes it.
7. Map what happened to an event. Recheck the scope, permission and source, then call `Decision::apply(event, now, exempt)`. Save the decision only if it returns true.

| What happened | `psyche_cognition::mind::decision::Event` |
| --- | --- |
| Selected, put in a model request, or delivery failed | None. The decision stays eligible. |
| Delivery uncertain | None until the host finds the receipt. |
| A receipt shows that the user got the question | `Delivered { at }` with the receipt's time |
| `Choice::Confirm` | `Confirm` |
| `Choice::KeepDeferred` | `KeepDeferred` |
| `Choice::Discard` | `Discard` |

An answer does not replace the receipt. If both arrive together, apply `Delivered` first, since a settled decision takes no more events. Saving the lifecycle must not change the source's revision, or a pending answer loses the question it belongs to.

Run `cargo test --locked -p psyche-behavior` from the workspace root.
