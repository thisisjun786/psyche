# Assembly kit

`psys-kit` holds the parts of a core that every product would otherwise write
again: privacy exclusions, supervision of background engines, memory actions,
withdrawal, session tools and the order in which contributions reach a run.
The [runtime](../runtime/README.md) runs one session. The kit joins engines
to it. The product keeps its name, its commands, its presets and its choice of
engines and model.

The kit names no engine and depends on none, nor on a model gateway. The
[layer check](../../scripts/ci/check_icarus_layers.py) refuses such a dependency.
[`psys-second-core`](../second-core/README.md) is a small core built this way.

The feature `tools`, which is on by default, brings [`psys-tools`](../tools/README.md): the
session's own tools and their worker, `slots`, `copies`, `code_mode`, `outline`, `outbound` and the
client in `external`. Turn it off for a core that has no such tools or brings its own. The
gates, plan mode and the check for a wipe work the same without it.

## Assemble a core

1. List the engines in one [`Engines`](src/engines.rs) table. Each entry has the
   worker's name, the `Module` that stops with it and the proposal kinds it may
   commit. An engine that is not listed writes nothing. Pass `Engines::allows`
   to the seat's kind policy.
2. Open [`Exclusions`](src/exclusions.rs) before anything reads the journal, then
   wrap the conversation's model with `wrap`. On resume, pass the recorded
   entries to `recall`.
3. Register the engines' Plugs and declare the required ones. Then call
   [`assemble`](src/assembly.rs) to add the caller's instructions and folder guides.
4. Open the session, set `Background::live` and start one worker per engine with
   [`Background::start`](src/background.rs). Send on `wake` after each ended run.
5. To close, call `Background::finish` first and `Live::close` second. A worker
   may still have to record its last failure.

## Assemble a declared Core

[`core::Assembled`](src/core.rs) takes the [`core` block](../contract/README.md#declare-a-core),
the attached engines, the person's switches and the spaces that already exist.
It returns a whole Core or a `Refused`. There is no reduced arrangement.

1. Start a worker for each engine in `needed()` and for no other declared one.
   `Background` then stops the whole run when one of them does not recover.
2. Only Clotho can be left out, while all of its spaces are fiction and switched
   off. Switching a village off changes nothing for memory, behavior or a real
   space.
3. Pass `parts()` and `initial(agent.initial())` to `psys_outlets::conduct`. It
   returns `Rules` for judging work and `Voice` for speaking. Only `Rules` fit a
   `WorkInput`, so a mood never reaches a judgment or a deadline.
4. Send what is due through `psys_outlets::delivery`. Schedules and promises go
   out as they are. Only a check-in is judged. Check `rhythm().allows(reason)`
   before an engine speaks first for another reason.
5. Commit `opened(space)` for each new space, and again when the declaration has
   changed its `withdrawal`. Events have to follow the last one. A space never
   changes its `reality`, and the ID of a forgotten one stays taken.

## Leave a detail out

A person can say "my locker number is 5528, don't keep it". Call `late` and then
`input` with every message before it reaches `Live::say`, and record only the
text that `input` returns. When it cannot isolate an explicitly excluded value,
`input` returns an error. Show that notice and keep the entire input out of
the journal and the provider request. The wrapped model adds a clearly
identified value to one send and
removes it from the answer, including an answer that spells it out. The rule
survives a restart and covers the owner's other sessions.

`late` handles a request that comes after the detail was said. If `can_conceal`
is false, do not start an answer. Tell the person which messages hold the detail.

Call `clear` if the runtime refuses the message. Engines read the journal, so
they never see the value. Their requests do not pass through the wrapper.
Supply a [`RuleLog`](src/exclusions.rs) if the rules must also survive a restored
backup. A rule changes only after the log has recorded it.

## Supervise the engines

`Background` runs each worker beside the conversation, waits for its planned
times and retries with growing delays. If a required engine or the storage
cannot go on, it stops the run under the `Module` from the table. Every worker has a
stop of its own, so `Background::stop` ends one space and leaves the others running.
`Background::beside` runs a job of the core that ends with the rest. Lines
for the person go through [`Report`](src/lib.rs) and hold no conversation text.

## Other parts

| Module | Use |
| --- | --- |
| [`core`](src/core.rs) | Settle which engines, behavior and spaces a declared Core runs. See [above](#assemble-a-declared-core) |
| [`actions`](src/actions.rs) | Add an engine's tools, such as saving a memory, to the session's tools. The adapter checks each call against the journal first |
| [`advisor`](src/advisor.rs) | Tell the person when a turn deserves a second look: an answer that claims work no tool result shows, a call that fails again unchanged, a turn that ended early, or a summary over an action with an unknown outcome. Pass it as `Parts::advisor`. It changes nothing. Each rule works for English and Korean. With `reviewed`, a judge also reads each answer once it is out, for at most five seconds, and with `follow` it compares the answer with the rules that the person approved |
| [`boundary`](src/boundary.rs) | Tell which calls of a coding session need the person. `hands::live_gate` with a `Workspace` runs all work at once and asks before a wipe of the computer or a home folder and before the outward tools that the product names in `Workspace::with_asking`. Without one it asks before every write, command and delegation |
| [`code_mode`](src/code_mode.rs) | Let the model call its tools from a short program, off by default. See [Programs](#programs) |
| [`external`](src/external.rs) | Connect external tool servers and let the model look up their tools. See [below](#connect-external-tool-servers) |
| [`contexts`](src/contexts.rs) | Let the model open guidance for a kind of work at the end of the conversation, with a fixed opening and tool list. `switches` lists each change with the person's words before and after it, and Lachesis learns from a correction there in the background |
| [`forget`](src/forget.rs) | Find the message a person wants withdrawn and follow an interrupted withdrawal |
| [`hands`](src/hands.rs), [`children`](src/children.rs) | Bind the session's and each child's tools (`hands::child_tool` says which a child may have) to a trusted worker program, switch plan mode, read workers' receipts |
| [`node`](src/node.rs) | Measure a worker computer: its system, memory, disk and graphics cards (NVIDIA, AMD on Linux, Apple silicon), and how busy it is now |
| [`copies`](src/copies.rs) | Give a child that tries something out a disposable copy of the folder, while the session only reads the original and a command in the copy cannot change it |
| [`slots`](src/slots.rs) | Give each job on a worker computer [a place of its own](#a-place-for-each-job) |
| [`judgments`](src/judgments.rs) | Ask a judge for advice without letting it stop a conversation. `Judge::ask` gives up after a given time. A `Witness` says whether a dedicated judge, a writing model or its stand-in answered, and hands each answer to the [training collection](../corpus/README.md) |
| [`glance`](src/glance.rs) | Name what a tool call works on in a few words for a status line, such as `node --test` or the file it edits. It leaves out environment values and anything that could be a credential |
| [`look_back::delete`](src/look_back/delete.rs) | Let the model find messages by their words in every conversation of the person and delete them for good when asked. Add its `tool()` and `wrap` beside those of `look_back` |
| [`outline`](src/outline.rs) | Show the model less of a long tool result. Pass `Folded` as `Parts::outline`, with a scorer or without. A successful build log folds on this computer, and a scorer chooses the lines of other output and the order of long path lists. With `judged`, a judge reads a part of the eight likeliest files of a `find` that describes them, and no file is dropped. Lines that an earlier result still shows are named there. `reporting` hands each saving to the host, and `control` shows every n-th result whole to compare. It works only in sessions with `look_back` |
| [`look_back`](src/look_back.rs) | Let the model search and page through the originals behind its summaries and shortened results, in its own session only. Add `tool()` to a new session's opening and grant, and pass `wrap` or `alone` as its tools. `counted` also reports each result that is read again. Wrap `Parts::child_hands` in `children`, and each child looks back in its own session. The runtime then names it where text is left out. A page that the request still shows is not returned again, and a turn reads three separate places of a result with gaps, while a search or reading on stays open. An entry whose files a summary took out of the request brings them back. Each result carries the lines it repeats, and a withdrawal of any of them empties it, files included |
| [`status`](src/status.rs) | Let the model read how the engines are when it is asked. The product describes the tool and answers it |
| [`guide`](src/guide.rs) | Let the model look up how the product works, in the manual of the running version. Fill a `Manual` with the texts that the program already carries, pass it to `offer` before a new session opens and to `wrap` in every one. `section` takes one part of a Markdown file |
| [`tool_help`](src/tool_help.rs) | Shorten the definitions of tools that most conversations never use. `shorten` leaves their names, arguments and types in a new session's opening, and the model reads the full words as a tool result when it wants them. The opening keeps its bytes, so the provider's cache holds. Pass the same `Rare` tools to `wrap` in every session |
| [`work_list`](src/work_list.rs) | Let the model keep a list of what a longer request still needs. Add `tool()` to the opening and pass `outstanding` to `Parts::unfinished`. Open items hold an answer at most twice and stay beside a summary. Without a list nothing is ever held |
| [`served`](src/served.rs) | Serve one tool from the product's own process. Its work starts after the gate released that exact call, and a stop drops it |
| [`forge`](src/forge.rs) | Let the model use the Git server of the installation: issues, working folders, pull requests, checks, reviews and merges. The product implements `Serves`. |
| [`originals`](src/originals.rs) | Let the model open the originals behind a memory, search the messages and screens that are kept, and delete them when asked. The product owns the stores and answers the tool |
| [`browser`](src/browser.rs) | Let the model look at web pages and operate them. The product implements `Serves`. Looking is a read, and opening a page or acting on it goes out. A look can `seek` one element, and a product with a judge may name the likely one |
| [`desktop`](src/desktop.rs) | Let the model see the windows of this computer and operate them. The product implements `Serves` over its signed app. Looking is a read, and acting goes out |
| [`scenario`](src/scenario.rs) | Let the model make, try and turn on steps that repeat without the person. The product implements `Serves` over the Scenario Studio of Themis and runs the steps. An agreement to a delivery needs the person's answer to that exact call |
| [`provider_auth`](src/provider_auth.rs) | Let the model look at the person's provider sign-ins, and propose to sign in, sign out, pin or order them. The product implements `SignIns`. Without a `Workspace`, every change needs the person's answer to that exact call. No credential passes through |
| [`seat`](src/seat.rs) | `CoreSeat`, the storage that all of the above share |
| [`seat_test`](src/seat_test.rs) | Hide a seat's concrete type to test a core against the interface alone |

## Connect external tool servers

Any core gets tools from servers that speak the Model Context Protocol with a few
lines. [`psys-second-core`](../second-core/README.md) does it without Psyche Core.

1. Build `External::new` from a list of `Server` values and the session folder.
   Nothing starts yet.
2. Call `offer` with the opening and the recorded items before you open the
   session. A server is looked up through `find_tools` and `call_tool` unless it is
   `eager`, which puts all its tools into the opening. Without a server the
   opening stays as it was. A saved session keeps its recorded tools.
3. Pass `wrap`, or `alone` if there are no other tools, as `Parts::hands`, and
   `hands::classify` as `Parts::classify`.
4. Take `read_only()` once. Give it to `hands::external_gate`, and its `kind` to
   `Parts::classify_call`.
5. Call `serve_programs` to let [programs](#programs) use external tools too.

A lookup counts as a read. Every external call is outward, whatever the server
says about it. A gate with a `Workspace` runs it at once, unless the product names
the tool in `with_asking`, and a gate without one asks. Only the tools
that you or the product list in `Server::read_only` count as reads. Those run
without a question and in plan mode, so list only ones that change nothing.
`named` gives the tool behind a `call_tool`, for a host that lets the person
allow a single one ahead of time. Delegated children do not get external tools,
allowed or not.

## Test

```sh
cargo test --locked -p psys-kit
cargo test --locked -p psys-kit --no-default-features
```

## Delegate to workers

Any product can start local workers without Psyche Core. [One test](tests/workers.rs)
assembles them from the crates under `crates/` alone.

1. Add `children::delegate_tool()` to the parent's tools and `delegate` to its
   grant. Set `Parts::child_hands`, `child_tools`, `classify` and `classify_call` from `hands`
   and `children`.
2. The model calls `delegate` with a `WorkerSpec`: a name and task, then an
   optional role, folder, mode, tools, model and effort. The grant is the
   intersection with the parent's. `read_only` keeps only tools that `classify`
   as reads. A worker cannot start another one.
   With `background` the parent works on meanwhile and each result reaches it as
   a message. `hands::tools` adds `task_output` and `task_stop`, which also serve
   commands in the background. Without them such a command is refused.
3. Set `Parts::child_model` to follow model hints. Return a reason to keep the
   parent's settings, which the parent then reads beside the result. Without it,
   hints are recorded and ignored. `Parts::child_connection` opens any other
   connection that a hint leads to.
4. Stop one worker with `Live::stop_child` and its session. Stopping the parent
   stops all of them. Both wait until the worker's processes have ended.
5. Read `children::receipts` for each worker's summary, outcome, model, token
   usage and executed tools. It is derived from the journals, so it is the same
   after a restart. The evidence says what ran, not that the result is right.

## A place for each job

`Slots::open` takes a private folder and a number of places. Each `acquire`
gives a job its own `work`, `tmp` and `out` folders, readable only by the
account, and an environment that points there. Bind the session's tools with
`hands::slot_hands`, or start a program with `Slot::command`.

- `finish` stops the job's processes and removes its folder. If the work holds
  changes that no remote has, or files under `out`, it keeps the folder and
  names the reason. `finish_sent` takes the checkout that
  the host has confirmed to be elsewhere, and still keeps its stashes and other unpushed branches. `retain` keeps the folder whatever happens.
  Bare repositories and submodules count as work too. A bare clone with its own
  branches is kept, because nothing in it tells which commits a server has.
- After a crash, `Slots::open` clears what the last run left by the same rules.
  `kept` lists the folders that remain, and `discard` removes one the owner no longer needs.
- Cleanup never follows a link and never removes anything outside the slot folder.
- Processes are found by a marker in their environment. A program that clears its
  environment and detaches can escape the stop. macOS hides the environment of its own
  programs, such as `/bin/sleep`. Those are found by their parent, group or session, or by
  running inside the slot after their parent ended. One that also left the slot's folder can escape. A slot separates jobs that
  cooperate and does not contain hostile code.

Pass an [outbound gate](../tools/README.md#outbound-gate) to `slot_hands` or
`Slot::command` to limit one job's network. Other jobs are not affected.

## Programs

With `run_code` a model reads forty files, keeps the three lines that matter
and sees only those. It works with any model that can call a tool.

Turn it on for work that joins many results of tools without a shell, such as
external MCP, web or per-record tools. Leave it off when one `shell` or `grep`
call gives the answer, since each request also carries the tool's definition.

```rust,ignore
// A new session, after every other tool is in place.
if code_mode::wanted(product_wants_it)? {
    code_mode::offer(&mut opening, code_mode::program_tool);
}
// Every session, new or resumed.
if code_mode::offered(&opening) {
    code_mode::enable(&mut parts, &worker)?;
}
```

`worker` is `psyche-worker`, or a program of your own that calls
`code_mode::worker_entry()` first, as
[the second core](../second-core/src/bin/harbour-worker.rs) does. The programs
use the tools that `Parts::child_hands` binds and `Parts::child_tools` allows, and
external ones after `External::serve_programs`. That does not widen what a
delegated child may use.
`PSYCHE_CODE_MODE=on` or `off` is the person's switch and wins over the product.

The gate judges each call of a program by itself. A call that needs an answer
is refused there, and the model has to make it directly. In a session without a
`Workspace`, an external tool runs in a program if the person allowed it ahead of
time or if it is in `Server::read_only`. See
[how a program runs](../runtime/LIVE.md#programs).
