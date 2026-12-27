# World engine (Cradle)

`psyche-world` proposes fictional encounters and daily entries. It needs a clock
from its caller, a schedule and a view of the commit seat. It opens no conversation,
performs no external action and grants no permission. Run its offline tests with
`cargo test --locked -p psyche-world`.

Cradle is [MIT licensed](../../LICENSE). The [licence policy](../../docs/licenses.md#licence-policy) lists the engine files that remain in the core.

The crate has two workers. `life::Living` carries a whole village from day to day.
`World` runs a fixed schedule of meetings and day entries that the caller writes.
Both use the engine name `world`, and a caller drives one of them on a seat.

## A village that lives from day to day

`Living::new(setting, seat)` takes the people, places, hours and first ties of a
village from the product. The engine holds none of its own.

| Question | Answer |
| --- | --- |
| Who owns the state? | The records on the commit seat, under the village's own owner. `Life` is those records applied in order and is kept nowhere else. Conversations live in other journals |
| What is in it? | World time, everyone's day and place, an open meeting, plans, ties and what each person knows. `Life::seq` is the last record applied |
| What wakes it? | The runtime driver. `wake_at` names the next time something is due, and the program also wakes it when a run in a conversation ends |
| Where does it go on? | After the last committed record. The same records give the same state without a model. A step that was not committed is chosen again under the same key |
| When does it stop? | When nothing is due it waits. After three steps in a row that it had to give up, the driver stops it, and the next start of the program tries again |

The model says what a character tries, says and feels. Code decides whether
they were free, could get there in time and found the doors open.

### When nobody is there

| Case | What happens |
| --- | --- |
| The person is away and Psyche is open | The village goes on. What a character lived is told in the next conversation |
| Psyche is closed | Nothing runs. At the next start, steps that are at most two hours late are still taken. Once a bedtime, a waking or the end of something planned is more than two hours past, one `gap` record closes the whole absence. It invents nothing, and people go on with their next waking |
| The village stopped after failures | No step and no model call until the next start. Conversations go on |
| Cradle is not selected | No step, call or note. The records stay. Selecting it again is the same as opening Psyche after an absence |

`Rules::grace_ms` holds the two hours. A step that yields to the person's work
is not committed and comes back whole. A driver gives a step at most three tries.
There is no limit yet on the steps or model calls of one day.

## Driving a fixed schedule

1. Give `Schedule::new` the product and person with agent `world`. Supply the same
   slots on restart and append future slots in order. Times are epoch milliseconds.
   The caller supplies the participants' character, place, availability and prior stance.
2. Start the seat once. Pass `World::new(schedule, seat, model)` to the runtime
   driver on each wake. The driver claims one step, runs it at idle priority and
   commits the proposal. When interrupted it releases the claim. `done` includes
   withdrawn keys and `seen` rejects competing writes to the same place.
3. A meeting opens without a model, records two developments and closes with
   both views and directional impressions. Absence ends it at opening. The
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
when its name is numeric. Cradle does not rewrite old keys. To avoid replaying
work during an upgrade, finish any open day with the old worker and start
the named schedule with the next waking period.

## Events and memory

Each optional timeline post belongs to its event and shares its commit. It has
an author and text. The worker assigns the event time as posting time. The product decides
whether to show it. A day draws on at most eight recent observations, including
unposted events. Each participant brings their own recent entries, views and
last impression of the other participant to the next meeting. Prose follows
the language of the character material.

`Memories` supplies an optional prepared snapshot per participant. Empty, failed
or pending snapshots leave the step usable. Memory references are checked at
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

In a meeting the same check protects each participant's earlier views, day
entries and last note about the other participant. Only the writer's own
view, note and post may repeat those passages. When both histories contain
one passage, either writer may reuse it in their own prose. Shared fields
still reject it unless it appears in the meeting's place, topic or observed
events. When a request is shortened, the worker
keeps one original meeting history and its observations locally for this check.
**The check cannot detect a paraphrase of private history or recalled memory.**
On the same worker, a retry of that step gets a brief explanation without
quoting the private text. Restarting loses the hint while the seat retains
the attempt count.

`changed_hint` offers a short model-only atmosphere note for the caller to
append when it changes. Supply the last recorded note after a restart.

## What remains open

The extraction method is intentionally open. `src/draw` owns the request,
answer shape, shortening and validation. Its `draw` function turns a step
and its material into a checked proposal. Today it uses one tool-free private
run with a stable lane and fixed instructions. Only input varies. A test
substitutes two scripted calls under the same recovery scenarios.

The inherited `src/world/` and `tests/world_runner*.rs` still belong to the
excluded core's database build. Agent identity and assignments stay in
[`core/src/world/`](../../core/src/world/). The [source table](SOURCES.md)
describes which decisions were modified for this worker.

[How the engines share responsibility](../../docs/decisions/0034-psyche-proposes-core-commits.md)
