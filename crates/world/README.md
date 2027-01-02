# World engine (Clotho)

> Clotho was called `Cradle`. Stored records and the file `cradle.json` keep that name, so existing data stays readable.

`psys-world` runs the field that agents live and work in: small spaces where they watch for
change, meet, live their days or weigh evidence.
It needs a clock from its caller, a schedule or an agenda, and a view of the commit seat.
It opens no conversation, performs no external action and grants no permission. Run its
offline tests with `cargo test --locked -p psys-world`.

Clotho is [AGPL-3.0-only](../../LICENSE).

## Spaces

A core declares each `space::Space` it needs and attaches it to one `Kernel`
together with the worker that moves it: a village (`Living` or `World`), a `Room`
or an `Observer`. Every space has

- a `reality`, `real`, `hypothetical` or `fiction`, settled when it is made. Every record of a
  room or an observer carries it. A life is always fiction. A hypothetical room plays a
  supposition through. What it concludes comes back as a labelled proposal and never as a fact.
- its own switch. `Kernel::running` leaves out what is off, and the rest runs on
  its own stream in the seat with its own lease and failures. `attach` refuses a
  worker that was made for another space, so no record can carry the wrong name.
- its own withdrawal. In a real space whatever was made from a deleted source
  goes with it. A fictional space keeps its events, names their influences as
  `basis` only and quotes none of them, not even the question or what was observed. A fictional space for drafts can ask for
  `Withdrawal::RemoveDerived`. A real one cannot ask for the opposite.
- its own answer to missed time: catch up, take only the latest of all that passed, or skip.
- its own `Running`, if the core named one. `Kernel::unattended` has the spaces that go on
  without a window, and `Kernel::running` all that are on.
- no limit, unless the core hands the kernel an `Allowance` with `Kernel::allow`. It is asked
  before each step that calls a model, and binds that one space.

Clotho brings no space, no link and no limit of its own. All of them come from the core.

| Protocol | What happens |
| --- | --- |
| `Observe` | Notices that the surroundings changed. An `Observer` has no way to ask a model. A `Board` also reads what changed |
| `BlindRound` | Everyone answers alone from their own evidence, then the evidence is compared |
| `Turns` | One speaks after another, up to a limit. Three or more talk by name and judgment |
| `DraftCritiqueRevise` | Everyone drafts alone, hears notes on the draft and revises it alone |

Two members simply take turns. With three or more, code picks the next speaker in this order:
whoever waited for longer than a full round, whoever the last words call by name
(`Room::with_names`), and whoever `Floor` finds has something to add (`Room::with_floor`).
Nobody answers themselves. Who had nothing to add is asked again only after someone else has
added something, so a talk without anything new ends after one round and every other one at its
limit. One turn is one step in the seat, so two never speak at once. `Opening` holds the
question and what was said in the open, never the evidence of one member. Without a `Floor`, or
when it cannot tell, people speak in the order in which they waited.

A talk can end before its last turn. After everybody has spoken, `Floor::settled` says whether they
agree, and then the comparison follows at once. Without a `Floor`, without an answer or in
doubt, the remaining turns are taken.

Each member can speak with a model of their own (`Room::with_profiles`). `Evidence::files` holds
pictures and other files beside the words, and only those who may see the evidence are shown them.

The unchanging part of a request comes first and what was added last, so the same bytes lead
every turn of a talk. A talk that grows long sends only what was settled, what is still open, the
evidence that was named and the last turns.

`Stop` ends one matter for good, and its records and receipts stay. A step that is out at that
moment cannot be committed any more, and `Minutes` no longer names the matter as current.

`Minutes` reads what became of each matter, and `Room::on_ended` rings when one is over. A
core can carry the conclusion to the person from there.

A room asks no model unless a matter is due. Members may share the same evidence.
Nobody votes. Each `Point` of an `Advice` cites evidence, code
looks up its quote, and `grounded` says whether it was found. Open
disagreements stay in `disputes`. `Advice::originals` counts the independent originals behind
the reasons: three who read the same one and agree are one, whatever they say.

What a space concludes is a proposal. Running tools belongs to Icarus, fixed
procedures to Themis, times to the core's scheduler, and goals, permission and
the final word to the core. `Advice::of` reads nothing from a fictional or a hypothetical space.

`space::alone` asks one model with all of the evidence, so that a core can
compare a room with it at the same cost. `psyche advise pair` does.
Real spaces also watch, as a domain zone,
which Psyche Core connects for a declared space with the protocol `observe`.

## Links between spaces

`space::Linked` adds to the questions of a room whatever another space passes on. An `Upstream` names
the causes: a `Reader` the originals that changed on a board, and `Concluded` the questions that a
room on real work answered. Only originals travel as evidence, word for word. A conclusion stands in the question and counts as none.

- One cause passes each link once. Its step is named by the cause, so a restart asks nothing again.
- A cause remembers the spaces it went `through` and never returns to one of them.
- A version that was overtaken, a stopped matter and a withdrawn original are no causes any more.
- A link works with Atropos switched off. Atropos never carries messages between spaces.

## The board

`space::board::Board` watches like an `Observer` and keeps what changed. A core implements
`Materials`, which names each original and the version of its text. What was there at the first look is
the baseline. A new version is pinned with its exact text, and then one cheap call says what it is
about, which sentences are worth keeping and whether something needs a longer look. Code keeps only
quotes that stand in the text.

A change that says nothing new costs no call. Empty lines and a second original with the same
text are told apart by code. For the rest a core can bring a `Sieve` with `Board::with_sieve`,
which sees the lines that differ from the version a model read last. Without a clear answer from
it, the model reads. Boards on one folder share what they read with `Board::with_peer`, so the same
words cost one call and not one for each space.

`Surroundings::look` tells three things apart: `Look::Seen`, `Look::Nothing` and `Look::Unknown` with
the reason why nobody could look. An `Observer` records when its sight is lost and when it comes back,
each as a `space_watch` with `last_ok_at`, the time of the last good look.

Each record is made from the original itself: `external/<id>` for all of its versions and
`external/<id>/<space>/<number>` for one, because each space counts for itself. So a memory or a notice can cite the original and never
Clotho's words. Withdrawing the first takes everything back, and it is not gathered again.
`Reader` shows the board to others, and `Board::on_landed` tells them when to look.

`space::research::Research` hands the open questions to a provider that answers hours later, through
`psys_outlets::delayed`. It asks the provider for `room` first, so waiting for other work of the host
uses up no attempt. A hand-in whose end is unknown is never sent again by itself. The answer
lies beside the original like everything else.

Every worker follows its stream through `src/stream.rs`. A wake asks the seat what
is new and what was withdrawn, and reads the past again only when something in it
was withdrawn. `cargo test --release -p psys-world --test speed -- --ignored
--nocapture` measures what a wake costs with a long past.

## Who the people are

Clotho keeps no persona. `Voices` is the port through which a core connects
Lachesis and Atropos. `read` is called once before the first line of a scene and
gives each agent a `perspective`, a `tone` and where they stand with the others.
`ended` is called once after the end was committed and reports what happened and
how each spoke to the other. When a room gave a matter up, there is nothing to
report but the end. A restart in the middle reads again, and the last
scene may be told again under the same `scene.id`. A `Voice` names in `sources` what it
rests on. Once one of these is withdrawn, the voice is read again before the next request.
What shaped only mood or closeness is named in `feelings`, and withdrawing it takes back
no line that was spoken. Judging in a real space is given the
`perspective` only. While colleagues talk in turns there, they also hear `Toward::at_work`, the manner
of people who know each other well, and nothing of why. Without `with_voices` people have only their names.

How two spoke is a report, not a change. Whoever keeps the voices decides what
becomes of it. The same goes for `took`, what someone says a talk showed them about
themselves. `held` says whether they really talked and did not just pass each other.
`Ended::of` reads it back from a stored record.

## More than one life

`Living::new` keeps the village on the stream it always had. `Living::in_space` runs a life in any
other fictional space, on the stream of that space and with its ID in every record. Any number of
them can run side by side, each with its own people, records and switch.

## Driving a world

1. Give `Schedule::new` the product and person with agent `world`. Supply the same
   slots on restart and append future slots in order. Times are epoch milliseconds.
   The caller supplies where the participants are and whether they are free.
2. Start the seat once. Pass `World::new(schedule, seat, model)` to the runtime
   driver on each wake. The driver claims one step, runs it at idle priority and
   commits the proposal. When interrupted it releases the claim. `done` includes
   withdrawn keys and `seen` rejects competing writes to the same place.
3. A meeting opens without a model, records two developments and closes with
   both views. Absence ends it at opening. The
   caller chooses the day slots and close. An open meeting finishes before new
   work. Each character keeps up to three distinct waiting times less than a
   day old. A single `gap/<character>/<from>/<to>` closes that character's
   older slots, including meetings with them. Other entries stay due.

## Naming a day

Set `Day.name` to a stable identifier for one waking period and `Day.close`
to the time the character falls asleep. The caller converts local times to
instants. A day can cross midnight or last longer than 24 hours. Each slot
must be distinct and strictly before `close`. A day with no slots still
has a close.

Use a different name for each day of the same character. Different characters
may use the same name. As with agent IDs, names must be nonempty, have no
leading or trailing whitespace and contain no control characters, `/` or `+`.
Keep the name and slot instants unchanged on restart. Entry keys are
`day/<agent>/named/<name>/<epoch-ms>` and the close key is
`day/<agent>/named/<name>/close`.

Older `day/<agent>/<UTC-day>/<ms-within-day>` and corresponding `/close`
records stay readable as history. They cannot complete a named step, even
when its name is numeric. Clotho does not rewrite old keys. To avoid replaying
work during an upgrade, finish any open day with the old worker and start
the named schedule with the next waking period.

## People from outside

A `life::ledger::Character` with `outside` set has no day and never asks a
model. `Living::with_guest` takes a `Guest`, which names whom they call on and
returns their words for each turn. The resident answers as in any meeting.
`Living::receives` tells why a call cannot be made, and `Living::awaits` which
turn the world waits for. The wait survives a restart and ends after
`rules.grace_ms`.

A guest offers and accepts in plain words only. When a talk with one closes, the
witness names the lines in which something was put forward, accepted or promised,
and code takes from those lines who said it. `Close.agreed` holds what stands and
`Close.proposed` what nobody accepted. Each becomes a `Plan` whose `by` names who
put it forward. It has no dated step, since nobody can tell when a guest is here,
and it stays open until a later talk says it was kept or let go, or the resident
drops it. Taking back a line it rests on takes it back too. One that repeats a
character's secret is not recorded.

A meeting does not supply `Character.secrets` before the two have talked in an
earlier one. Until then the character only learns how many they hold, and an
answer that repeats one is refused. The character's own day requests do hold
them. Text in `knows` is ordinary knowledge. A character may bring it up in a
talk when it helps, even if the other does not know it yet. A character with
secrets is also told which lines to keep back: those that repeat part of a
secret, or say in English or Korean that they are secret, hidden or untold.
This is guidance to the model, so put what must stay hidden in `secrets`.

`Character.wants` is optional and separate from both. It holds what the
character hopes to get out of a talk, such as a refund a practice customer asks
for or a night's shelter a game character needs. Only that character's own
turns receive it, and they may say it and explain why. When the want itself says
that a reason is to stay private, they are told to leave that reason out and
still go after the want. This is guidance to the model, not a check on the
answer. Before the first talk,
a want that repeats a secret is left out of the request. Put goals and ordinary
circumstances in `wants`, and what must stay hidden in `secrets`.

`Toward.closeness` shapes how warmly a character speaks and how far they go to work
things out. A first refusal does not end a talk, nor does a plan to talk later.
Characters settle on the spot what they can, and leave after both have said
goodbye. They may still walk out on someone hostile. `Rules.turns` ends a talk
after 20 turns unless the product sets another limit. For the last four turns,
or the last third of a shorter talk, they open nothing new and settle what is
still open. Line breaks in what they say become spaces.

## More than two in one talk

Whoever seeks someone in a talk that is still going on joins it, and so does a character whom
someone in it seeks. Who only happens to be at the same place does not. `Encounter.joined` names
them, and the meeting keeps the ID of the first two. The next speaker follows the same rules as
in a room: nobody twice in a row, whoever waited too long first, then whoever was called by name,
then `group::group_turns`. Code decides it from the records, without a model call. When one
leaves, the others have one last line each. Each request holds only what its own character knows. A secret
may be told only if the character has talked with everyone present before. All of them remember
the talk, and a promise made there stays plain speech: only a talk of two makes a dated plan.

## Events and memory

After a talk each resident notes what they said and what was offered, agreed or
promised, with who did it. `Life::told` keeps the notes of the last three talks
with each person. Only their author sees them, and only in the next talk with
that same person. They are left out once a line of that talk is taken back, and
a note of a secret that was never said aloud is not kept.

A character has the last two days in mind in detail and older ones as nightly
summaries. A meeting that left an agreement or a matter open stays in mind until
that is settled, up to 16 meetings.

Each optional timeline post belongs to its event and shares its commit. It has
an author and text. The worker assigns the event time as posting time. The product decides
whether to show it. A day draws on at most eight recent observations, including
unposted events. Each participant brings their own recent entries and views
to the next meeting. Prose follows
the language of the character material.

`Memories` supplies an optional prepared snapshot per participant. Empty, failed
or pending snapshots leave the step usable. A snapshot holds at most 512 bytes
and names every source it rests on. It is recalled once for a scene, after `Memories::prepare`, which may wait for a store. If one of them is withdrawn, the whole
snapshot stays out of the step. Build it with `Memory::gather`, which takes
whole statements in your order while they fit. It leaves out those that say
they are secret and those with a credential, an address, a long number or a
code, because the check below finds copied passages and not single words.
In `life` only the character's own requests contain it, and they are told to
act on it without repeating it. Memory references are checked at
claim and commit. The same applies to outside plans and observations. A lost
observation is omitted, a lost plan skips the step, and a completed event
depends only on World records.

Before proposing an event, the worker checks every answer string, including
views and posts, for copied passages. Comparison ignores case and folds
punctuation and whitespace into word boundaries. Comparison skips Unicode
default-ignorable characters, including zero-width joiners and variation
selectors. Prose containing only whitespace and these characters is refused.
Accepted text retains its original joiners and selectors. Hangul, kana and Han
runs can match across spaces. Five consecutive words or ten consecutive
Hangul, kana or Han characters count across sentence boundaries. A complete sentence
counts from three words or eight such characters. Two words from the end
of one memory joined to two from the start of another also count.
A whole memory counts from two words or eight Hangul, kana or Han
characters. This lets a diary mention a name such as 리드. It also means
that a short unspaced sentence such as 下雨了 can pass even when copied.
A two-word memory such as 비가 왔다 still blocks 아침부터 비가 왔다.

In a meeting the same check protects each participant's earlier views and day
entries. Only the writer's own view and post may repeat those passages. When both histories contain
one passage, either writer may reuse it in their own prose. Shared fields
still reject it unless it appears in the meeting's place, topic or observed
events. When a request is shortened, the worker
keeps one original meeting history and its observations locally for this check.
**The check cannot detect a paraphrase of private history or recalled memory.**
On the same worker, a retry of that step gets a brief explanation without
quoting the private text. Restarting loses the hint while the seat retains
the attempt count.

## A stronger model for meetings

`with_meetings` on `Living` or `World` asks for held meetings with a profile
of their own, marked `CallKind::WorldMeeting` so that a host can also route
them to another connection. In `life` these are the turns of a meeting and the
accounts of how it ended. Days, nights and passing exchanges stay on the
ordinary profile and `CallKind::World`. Without `with_meetings` everything
does. The choice changes neither the instructions nor the input.

## What remains open

The extraction method is intentionally open. `src/draw` owns the request,
answer shape, shortening and validation. Its `draw` function turns a step
and its material into a checked proposal. Today it uses one tool-free private
run with a stable lane and fixed instructions. Only input varies. A test
substitutes two scripted calls under the same recovery scenarios.

Assignments stay with the core. The [source table](SOURCES.md)
describes which inherited decisions were modified for this worker.

[How the engines share responsibility](../../docs/decisions/0005-psyche-proposes-core-commits.md)
