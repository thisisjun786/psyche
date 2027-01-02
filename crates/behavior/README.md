# Lachesis

> Lachesis was called `Pieria`. Records and plug names keep the old name ([0012](../../docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names)).

`psys-behavior` compiles a product's agent definition, selects evidence for a turn and keeps what the person wants from their agents: corrections, contact limits, promised reports and open decisions. The host owns the session, tools, record and model. Every part works without Psyche Core, so any core can use it.

```rust
use psys_behavior::Definition;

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
# Ok::<(), psys_behavior::Invalid>(())
```

Supply trusted configuration at session creation. `product` and `name` are display names of 1–64 Unicode characters. Start and end each with a letter or digit. Inside a name, you can also use single spaces, dots, straight or curly apostrophes, hyphens and underscores. For example, `Harbor Desk`, `Dr. Kim`, `O'Connor` and `김 하늘` are valid. Repeated spaces, line breaks, control characters, backticks and markup are rejected.

Voice, duties and method require nonblank text. The combined limit is 128 KiB of UTF-8, including rules, specialist text and required tool names.

List required tools in `needs` or use `&[]` when none are required. Pass the actual session inventory to `compile` or `Behavior::new`. A missing tool prevents opening the session. Backticks are ordinary text. A branch name like `main` has no effect on tool selection. For a method mentioning `send_mail(to, text)`, declare `needs: &["send_mail"]` if the tool is required. The list adds no instruction bytes.

The [common rules](shared.md) always come first for an agent that works. A character or companion that only talks can use `Conduct::Conversation` with `Definition::compile_as` or `Behavior::with_conduct`. Its instructions open with a [short floor](conversation.md) about speaking in character, stated limits, outside content, corrections, permissions and secrets, so its own voice leads. It may leave out its name, duties and method. Choose the conduct from what the product declares, never from a conversation.

Lachesis uses a `name` exactly as written and never guesses what kind of name it is. A named agent that works reads `You are Mara, a Harbor Desk agent.` One that only talks reads `You are Mara.` Put a description such as "a retired baker" in the voice, or leave the name of a conversational agent empty.

Pass a trusted procedure or worker kit selected by the host to `Definition::compile_with_specialist(tools, specialist)` or `Behavior::with_conduct(owner, definition, conduct, tools, specialist)`. It follows the common rules, ahead of product rules and agent identity. The ordinary constructors omit this section. Each product chooses when to reply and how to corroborate outside claims.

A single legacy `{{shared}}` marker in product rules now separates two product sections. It cannot move or duplicate the common rules. Repeated markers are rejected.

| Plug | Input | Result | Missing or late |
| --- | --- | --- | --- |
| `Behavior::new(owner, definition, tools)` on `session.instructions` | Owner and session at creation | All stable text in `fixed`, empty `session` | Host refuses to start after 5 seconds |
| `Context::new(owner, notes)` on `words.heard` | Owner, session, new words and call context | Snapshot notes with visibility and source revisions after those words | Host proceeds without notes after 1.5 seconds |

The host binds the display identifiers to an owner. Both Plugs reject other owners and cancelled or expired calls. The host enforces deadlines, discards late or cancelled answers and records failures. Keep the snapshot callback short. Its combined text limit is 16,000 characters. Keep dates and news in dynamic notes. A failure discards the entire answer.

Record the answers before sending. Replay recorded instructions and notes on resume and retry. Changed definitions apply at the next creation. Removing a Plug stops future contributions and leaves earlier bytes intact.

## Select evidence before recording

At the [session Outlet](../runtime/src/host/session.rs), opt in with `place_with(id, &assembler, &restore)`. Plain `place` keeps the original whole-answer behavior.

* Set `Assembler::window` to the model limit. Supply a monotone input meter that counts the complete request, including tool schemas and provider framing. Lachesis reserves `max_output` separately. The replay already includes the latest words.
* Use `allows` to check each source revision for **all** recipients. A model-only note leaves an authorized public copy eligible for selection.
* Use `classify` to map trusted product, recall, event and reviewed method metadata to `Evidence`. Return `None` for stale corrections, closed duties or untrusted offers. For retained summary notes, the Plug name is empty. Identify their corrections from trusted source revisions. Keep exact quote ranges relative to the original `Note.from` order. Set `collected` if the collector already leaves out what the request shows. Otherwise an optional note that cites the same source as another counts as a paraphrase and is dropped. The selector keeps notes intact, reserves current corrections and accepted obligations, then takes the highest ranked optional prefix that fits.
* Give each session writer exclusive use of its collector. The host's `restore` callback receives the session key and surviving recorded notes. For Atropos, filter to its opening and heard Plug names and call `Engine::restore` with those notes. This replaces the collector's working view before and after collection and again after a successful append. Only the journal establishes delivery.

Send only after `Placement::Recorded` and the usual source checks in `history::prepare`. For `NeedsCompaction`, shorten history and retry the pending ID. For `UnavailableHistory`, rebuild for the audience before retrying. Reopen an uncertain write and consult the journal before repeating placement.

## Select an action and apply corrections

Answer a direct question without a judgment. The main model gets the persona, corrections, commitments and selected notes, and decides how to reply. A judge ahead of it would add latency, a second call and needless silence. Judges are asked about outreach timing (`advice::speak_first`), joining a group chat (`advice::Turn`), and after a turn about what the message meant for later, about repeated corrections (`adaptation::Core::generalize` and `adaptation::restated`) and about promises.

Where several people talk and nobody addressed the agent, give `advice::Turn::decide` the current visible evidence, the core's verified skills and registered delegates, and its quiet preference. A single judgment batch checks response type, willingness and evidence. Abstention produces silence. Cancellation, a stale scope or an outage stops the decision. A proposal carries no execution authority.

Nothing in Lachesis builds a `Turn`. A host where several people talk does. Psyche Core asks it for each member of a shared room of three or more, after code has looked for whoever waited too long or was called by name. Silence and doubt never take away anyone's turn.

For a message nobody is waiting for, such as a check-in, call `advice::speak_first`. The message is already written, so the judge only chooses between sending it and silence, and separately says whether it is welcome. Both must clearly agree, and doubt is silence. A request for quiet, help that was turned down or is no longer needed, a meeting, concentration, sleep, small talk, repetition, unrelated messages and mere comments on what the person is doing call for silence at every level. The product chooses what else is a reason to speak:

| `Proactivity` | Reasons to speak first |
| --- | --- |
| `Conservative` (default) | The person asked for it, a promise or deadline is due or at risk, or it prevents a clear mistake |
| `Balanced` | Also when they ask for help, are stuck, or visibly lack the very thing the message offers for an unfinished task |
| `Proactive` | Also a specific and useful offer for the current work at a natural pause |

For each case, including after resume, rebuild `adaptation::Core` from current decisions and direct source revisions. Resolve each original case only if the full target audience can still use that revision. Only methods can cross recipients, with separate approvals for both audiences. A conflict or withdrawal suspends the rule. Set the repetition threshold in the host.

After a correction repeats, the host can call `Core::generalize`. It asks whether it holds for other cases and compares it with every other current correction visible to that audience. `Verdict::Supported` lets the host submit the rule for review. A recorded or judged conflict always gives `Verdict::Conflict`, and doubt gives `Verdict::Hold`. The verdict never changes `Core::evaluate`. On a judged conflict, ask the person and record `Status::Conflict` in the core to suspend the rule.

`habits::Habits` below does all of this with the core's own record.

Keep the owner's voice and private material outside a worker's request. Build work requests from [`voice::Rules`](src/voice.rs) and spoken text from `voice::Voice`. They are separate types, so a work request cannot take the voice.

## Run the whole engine

`lachesis::Lachesis::open` joins the parts below behind one set of calls. A core turns on any combination of `parts::Parts`:

| Part | Keeps |
| --- | --- |
| `rules_and_intervention` | Corrections, approved rules, contacts and promises |
| `self_preference_and_growth` | The agent's own preferences and what it learned about itself |
| `mood_and_closeness` | Mood, closeness and how the agent addresses the person |

A part that is off writes no record and adds no note.

1. `Lachesis::heard` reads each message before it goes to the model. A clear request takes effect at once.
2. `register(plugs, talks)` places the notes. Pass `talks: false` for a session that only works. It gets rules but no mood or closeness.
3. `after_turn` learns in the background.
4. `rules` returns what work may use. `voice` returns how the agent speaks. `Voice::text(Channel)` is the one place that words come from for a conversation, a space and a notification.

`persona::Persona` stores changes, never a running score. Mood and closeness are integers computed from those changes, the version of the decay rule and the time of reading, so a restored record gives the same result without a model. `Persona::tidy` lets the model look at and clear its own state. `persona::Temper` says whether the agent checks before it becomes casual.

`people::People` answers who the agents are wherever several of them speak. `spoke` keeps how one talked to another. With `with_judges`, `lived` weighs a talk that ended in a story: it can change their mood and closeness, and at most once a day add a taste or trait that the judge confirms. What they say about how careful or punctual to be at work never becomes one. Agents who know each other well get `Stance::at_work`, a manner for working together that carries no reason and reaches no judgment.

`promise::spoken` finds a promise with a clear time in an answer, in English or Korean. `contacts::Room::keep_word` books it once. If you book in the background, call it again before `contacts::Room::heard` whenever `promise::cancels` recognizes the message, so that a quick "Cancel that" finds the promise. `Room::after_turn` asks a judge about the rest: a statement with a clear time that may be a promise, and words that may call one off. Doubt books and cancels nothing. `promise::kind` tells a reminder, which is passed on word for word, from work that the agent owes. `space::focus` tells work from everyday talk, so that village life stays out of a work answer and a work rule stays out of the village. What the run was declared as comes first, and the words decide only in an open conversation with a companion.

## Keep corrections, contacts and open decisions

Three engines keep durable state in the core's commit seat. They need no runtime of their own. The core lends them four small ports from `host`:

| Port | What the core supplies |
| --- | --- |
| `Host` | Clock, time zone, sleep, privacy exclusions and a line for diagnostics |
| `Conversation` | The latest message, the notes still shown and the recent lines a judge may read. Optionally, where the agent switched to a kind of work |
| `Judges` | One judgment snapshot over named sources, and the least confidence that counts |
| `Store` | The core's `SessionSeat`, narrowed to Lachesis's own rows |

* `habits::Habits` keeps corrections. `hear` reads every message of the person and keeps a plain lasting request at once. `after_turn` asks a judge what the message meant: a correction, one that lasts, an answer to the agent's question or the end of a rule, in any wording. Without a judge only the plain wordings of `speech` count, and a message waits until one has read it. `corrected` ends a rule whose words another engine was told to correct. `correct` saves one the person classified, `decide` approves, suspends or withdraws a rule, and `list` shows them. A first correction holds in its own case. A lasting one, as in "From now on", holds in every case of its task and recipient. A request for one time only is never kept. `Habits::with_reach` sets how far rules go: tone belongs to one agent, work to the project and all its agents, and anything unclear to that agent in that project. `offer` asks once about a taste that keeps coming back. An approved rule is a record of its own with text, scope and version, so forgetting the conversation leaves it. `approved` lists only such rules, for a host that looks at finished answers. Corrections that differ only in politeness, framing or Korean endings count as one rule. Register `habits::Corrections` and `habits::Tone` on `words.heard` to place them beside each message, and give both names the priority of a correction.
* `contacts::Room` is one room per person for all agents of a product. It enforces the person's preference, quiet hours, a cap per window and a growing gap, asks the judge at the policy's `proactivity`, and posts promised reports when due, whatever the limits or the preference. `run` hands the host each `Notice` and records a report only after the host answers `Shown::Yes`. A promise carries the place given to `Room::with_origin`, and `contacts::Promises` lets a host deliver reports while no conversation is open. Record the result with `reported`, and the agent reads about it beside the next message of that conversation. Work that the agent promised comes as a `Notice::Report` whose `kind` is `Kind::Action`: the host starts a turn for it with `Room::begin`, ends it with `Room::rest` and records the result with `reported`. Register `contacts::Commitments` on `words.heard` to remind the agent of open promises.
* `notices::Notices` is the queue for news that nobody asked for, such as a change in watched work. No kind of news has a fixed place. The judge weighs how much it matters, the conversation, what is promised, the rhythm the person set in words and how they took earlier news, and answers with now, a later bundle or hold. Each answer keeps its reason. Without a judge news waits, unless the person named a clear time for it. `Room` has the last word, so a stop and quiet hours hold here as well. Fiction never gets in. The core writes and shows the line through `notices::Port`. Promised reports never pass through here. Register `notices::Untold` on `words.heard` so that the agent can answer when the person asks for news.
* `questions::Questions` keeps decisions the person left open. The core binds whatever owns the review dates through `questions::Lifecycle`.

Every write compares the last row it read, so two processes can never spend the same allowance or settle one decision twice. Forgetting a message erases what was made from it, except a rule the person approved. If Atropos is linked too, pass `Habits::withdrew` to its `Engine::with_withdrawn` and register its plugs inside `habits::Fresh`, so that a withdrawn rule never comes back as a memory, also right after another window withdrew it.

### Learn after a turn

Call `Habits::after_turn` in the background once a turn has ended. It asks the judge which similar corrections mean the same and whether a repeated one holds elsewhere. If the core supplies `Conversation::switches`, it also asks whether the person's next message called a switch the wrong kind of work. Such a switch is kept with both messages for its own case, and the two latest ones follow each later message as hints. It then runs each `habits::Learner` that the core added with `with_learner`. A learner reads the latest corrections and can prepare up to two short hints for the next message, for example about how the person sorts requests or when they move on. No learner is built in.

Nothing here delays a turn. Reading the next message only picks up hints that are ready. They follow the message as a note like a correction does, and the fixed instructions stay byte for byte the same. A hint has to cite the corrections it came from, so it leaves with them. It approves nothing.

## Read a request for quiet or a lasting correction

`speech::intent` recognizes a direct request in English or Korean to stop contact or not to disturb, without a model. It returns `Unclear` for quotations, questions, reported speech and requests about someone else. `Unclear` is neither a stop nor a welcome reply. `speech::correction` recognizes a lasting change the person asks for, as in "From now on, use commas" or "앞으로 이모지는 빼줬으면 해". `speech::once` recognizes a request for one time only, as in "Just this once" or "이번만". A lasting phrase about a single item, such as "앞으로 이 PR 요약해줘", is no correction either.

```rust
use psys_behavior::speech::{Intent, correction, intent, once};

assert_eq!(intent("당분간 연락하지 말아줘"), Intent::Stop);
assert_eq!(intent("Don't bother me"), Intent::Quiet);
assert_eq!(intent("고객한테 연락하지 마"), Intent::Unclear);
assert!(correction("앞으로 가격은 쉼표를 넣어서 써줘"));
assert!(once("이번만 표로 정리해줘"));
```

## Ask about one open decision

`decision::question` picks at most one decision to ask about: the one whose review date is oldest within the reader's owner, seat and project. It is a pure function. It records nothing, sends nothing and never mentions what it left out.

```rust
use psys_behavior::decision::{Choice, Entry, Reader, question};
use psys_outlets::{Owner, outlets::SourceRef};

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

Lachesis does not depend on Atropos. A trusted host that links both connects them:

1. Authenticate the session and build `Reader` from it, never from model text or request fields.
2. Read the stored decisions under the database's row-level security. Drop withdrawn sources.
3. Keep those where `psys_cognition::mind::decision::Decision::eligible(now, exempt)` is true. `exempt` marks a pinned or permanent record. Lachesis cannot check this again.
4. Build one `Entry` for each. `review_due_at` is `Decision::review_due_at().0`, in milliseconds since 1970. Copy the owner, seat and project from the stored row, never from the reader.
5. Call `question`. `allows` must confirm that everyone who will see the question can read that exact, current source revision.
6. Show `text` and the three options, and keep `source` with the pending question. Treat the text as data. If a note carries it to the model instead, set `Note.from` to that source so that a withdrawal removes it.
7. Map what happened to an event. Recheck the scope, permission and source, then call `Decision::apply(event, now, exempt)`. Save the decision only if it returns true.

| What happened | `psys_cognition::mind::decision::Event` |
| --- | --- |
| Selected, put in a model request, or delivery failed | None. The decision stays eligible. |
| Delivery uncertain | None until the host finds the receipt. |
| A receipt shows that the user got the question | `Delivered { at }` with the receipt's time |
| `Choice::Confirm` | `Confirm` |
| `Choice::KeepDeferred` | `KeepDeferred` |
| `Choice::Discard` | `Discard` |

An answer does not replace the receipt. If both arrive together, apply `Delivered` first, since a settled decision takes no more events. Saving the lifecycle must not change the source's revision, or a pending answer loses the question it belongs to.

Run `cargo test --locked -p psys-behavior` from the workspace root.
