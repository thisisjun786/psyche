<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Psyche Core JSONL v1

See the [licence](../../LICENSE).

Follow the [installation guide](README.md).
Launch `psyche rpc` for a new session or `psyche rpc --session SESSION` to
open or create a known ID. One process serves one session. Wait for `ready`. Write one UTF-8
JSON object per line to stdin and read flushed lines from stdout continuously.
Add `--interactive` only for a person at a screen that can mark an unfinished answer and
replace text. Then `text` arrives while the model writes, also beside the engines, and
`session_title` names the conversation. Never forward such text anywhere before `done`.
Diagnostics go to stderr. End each request with LF. The limit is 1 MiB
including LF. A malformed line produces an error without echoing its contents.

Set `ICARUS_BASE_URL` and `ICARUS_API_KEY` in the environment. Both API
formats accept the root with or without a final `/v1`. The engine accepts
no other variable names or default address. If either value is missing, the program
fails before sending a request. The app never prints the settings. Gateway
keys shorter than eight bytes remain ordinary text when they occur in content.

Psyche Core reads `PSYCHE_HOME` (default `$HOME/.psyche`), `PSYCHE_MODEL`
and `PSYCHE_FORMAT`.

For measurements run these commands. The second `run` with the same
name continues the session. `run` keeps the effort chosen at creation. It prints
the final answer. Add `--jsonl` to stream events. `cache` is read-only.

```sh
psyche run --model M --effort E --sessions DIR --session NAME "Explain this file"
psyche cache --sessions DIR --session NAME --jsonl
```

`psyche run` never waits for permission. Reading tools need no permission.
Use `--allow NAME[,NAME]` for a comma-separated list of tools or `--allow all`
for every tool. This applies only to the current run and is never saved in
the session. Policies and plugs can still refuse an action. The model learns
of each refusal and can finish its answer. If any action was refused, `run`
names the refused tools on stderr and exits with code 6.
With an unfinished session, `run` records the new words before revival.
The same run reads them after earlier work settles and before the next
request. A grant normally covers only acts first proposed after this
invocation opened the session. An earlier outward act can proceed if the
journal already records approval for that exact proposal, recovery confirms
it never started and the current `--allow` covers it. The same rule applies
in a child. `run` refuses unanswered older permission requests (code 6).
It always answers `unknown` questions with No, even with `--allow all`,
and reports the unknown outcome to the model and stderr (code 7). A complete
answer still prints. Failure (1) takes precedence over unknown outcome (7),
which takes precedence over refusal (6).

## Requests

Each line below is a separate example of the indicated `Request` variant
in [protocol.rs](src/protocol.rs). Choose a new positive integer `id` for
each request. The runtime supplies `run`, `message` and `permission` identifiers.

```jsonl
{"type":"prompt","id":1,"text":"Read the guide."}
{"type":"take_back","id":2,"message":"m1"}
{"type":"words","id":3,"run":"r1","when":"interrupt","text":"Focus on setup."}
{"type":"words","id":4,"run":"r1","when":"follow","text":"Then summarize."}
{"type":"prompt","id":37,"text":"Summarize it.","files":["/work/plan.pdf"]}
{"type":"stop","id":5,"run":"r1"}
{"type":"decision","id":6,"run":"r1","act":2,"revision":1,"permission":"p1","allow":false}
{"type":"status","id":7}
{"type":"history","id":8}
{"type":"shorten","id":9,"words":"Keep the build steps."}
{"type":"close","id":10}
{"type":"replay","id":11,"after":32}
{"type":"change_model","id":12,"model":"example"}
{"type":"change_model","id":32,"effort":"high"}
{"type":"change_model","id":36,"model":"example","provider":"claude"}
{"type":"compact","id":33,"focus":"Keep the file names."}
{"type":"forget","id":13,"seq":2}
{"type":"decision","id":14,"run":"r3","act":1,"revision":1,"permission":"p3","allow":false,"refusal_reason":"Keep my draft."}
{"type":"set_case","id":15,"task":"invoices","case":"march","recipient":"sam"}
{"type":"correct","id":16,"seq":2,"kind":"method","change":"Put commas in every total."}
{"type":"decide_rule","id":17,"rule":"1f0c2a9b","decision":"approve"}
{"type":"rules","id":18}
{"type":"contacts","id":19,"preference":"notifications_off"}
{"type":"promise","id":20,"promise":"backup-1","due_ms":1700000000000,"text":"The backup finished."}
{"type":"check_in","id":21,"text":"How did the review go?"}
{"type":"offer","id":22,"path":"plan.txt","before":"Friday","after":"Monday"}
{"type":"undecided","id":23,"seq":2,"text":"Which bank to use"}
{"type":"decide","id":24,"decision":"5b1e09c4","choice":"keep_deferred"}
{"type":"check_in","id":25,"text":"Want a hand with that build error?","activity":"Ran the same failing build five times."}
{"type":"set_mode","id":24,"mode":"plan"}
{"type":"person_input","id":41}
{"type":"skills","id":25}
{"type":"use_skill","id":26,"skill":"tdd"}
{"type":"use_skill","id":27,"skill":"dw","text":"Why is startup slow?"}
{"type":"map","id":28,"action":"status"}
{"type":"map","id":29,"action":"check"}
{"type":"map","id":30,"action":{"brief":{"card":"berths/waiting-list"}}}
{"type":"map","id":31,"action":{"record":{"entry":"decision.json","aligned":true}}}
{"type":"goal","id":36,"action":"status"}
{"type":"goal","id":37,"action":{"open":{"name":"quay","cards":["berths/waiting-list"],"method":"tdd"}}}
{"type":"goal","id":38,"action":{"begin":{"goal":"quay","step":"berths/waiting-list/red"}}}
{"type":"goal","id":39,"action":{"done":{"goal":"quay","step":"berths/waiting-list/red","seen":true}}}
{"type":"goal","id":40,"action":{"close":{"goal":"quay","reason":"The harbor moved"}}}
{"type":"debug","id":34}
{"type":"spaces","id":41}
{"type":"models","id":35}
```

`Prompt` starts work while idle. `TakeBack` retracts only unsent input.
`Words` with `when` set to `interrupt` records the words immediately and
cancels the current model call or running tools. The next request waits
for confirmed tool exit and includes the results before the new words.
If exit cannot be confirmed, the run ends with `StillRunning` and returns
the unread words. An interrupted action may already have taken effect.
`follow` waits until the current work finishes. `Stop` requests cancellation.
Keep reading until
`stopped` or another terminal event. Never infer cancellation from silence.
`Decision` must echo `run`, `act`, `revision` and `permission` in the
same session. Act numbers restart in each run. Only the
recorded action can run. The question contains the exact JSON arguments
as a string. The reply carries no replacement arguments. `taken:false`
means the answer arrived late. Resume reissues unanswered questions.

Only a refusal can include a string in `refusal_reason`. Omission, null
and blank text mean no reason. On an accepted refusal, Core records the
words in the matching `decision` receipt, preserving whitespace and applying
the session's exclusions. If filtering fails, Core omits
the words and the refusal still stands. Late decisions have no reason in
their receipt. Only the decision is durable. The words stay out of the
journal, replay, conversation history and model requests.

In `psyche-terminal`, Enter alone refuses. Press `r` to type or paste a
reason, then Enter to refuse. In this editor Tab cannot grant permission
and Esc refuses without the note. A new question clears the draft.

### File changes and undo

Core has no standalone undo command. A proposed restoration can use an
exact `edit`. Its `permission.arguments` is the loss preview contract for
both forward and inverse edits. Show `path` and every pair in `edits` in
order. Each `oldText` is the text that would be lost and `newText` is its
replacement, including an empty string for deletion. For example, restoring
a draft might replace `"draft"` with `"original"` in `notes.txt`.
The worker requires a unique exact match for each change and rejects the
batch if a match is missing, ambiguous or overlaps another change.

Use Core's proposal, never a local file comparison. Show the full arguments
as well as the preview. Start on Refuse and keep Allow locked until the last
page has been shown. Tab selects Allow once and Enter confirms it. A changed
proposal starts review over. Each file needs its own decision. Never infer
that an arbitrary write has a safe inverse.

### Other requests

`Spaces` lists every space beside the conversation and changes none: its `kind`, its `reality`
(`real`, `hypothetical` or `fiction`), its `state`, who opened it and the latest line. Words in the
conversation open and end spaces.
`Status` and `History` return snapshots. `Shorten`, `Compact` and `Close` require idle.
`Forget` takes the sequence of a user message from `History`. The runtime
withdraws its source from the commit seat before recording the withdrawal.
Later requests replace the message with `[withdrawn by the user]` and
rebuild affected summaries. The first receipt for the changed input reports
`withdrawn`. An unavailable message cannot be selected.
A `privacy_notice` before `accepted` describes the local scope of an exclusion
or release. Discard the submitted text instead of echoing its private value.
When the notice precedes `forget_question`, read its scope to see whether
Core set a rule. An earlier message may still hold the value. If Core cannot
isolate it, Core requests a stop for the active run. Handle `still_running`
and `stopped` as for a direct stop. Answer the question to withdraw the
proposed message.
A notice with `id` 0 after `ready` reports a removal that is unfinished or has
just been verified, or that the folder stays in files because PostgreSQL is missing
or did not start. Show it. It is not repeated in the same connection.
A detail for one private answer requires an idle session. While that detail
awaits its first send, additional words return an error without replacing it.
Wait for the answer or stop the run before resubmitting those words.
An instruction in `prompt` or `words` to forget a named message follows the
same path. `Forget the cache` names none and goes to the model.
A `forget_question` lists matching sequences and the proposed whole message.
An immediate affirmative reply refers only to that proposal. An empty list
and null proposal require a new selection. Only `forgotten` confirms
withdrawal. On `withdrawal_unconfirmed`, reopen and check history before
retrying. A write may already have committed.
`Replay` returns journal events with `seq` greater than `after` and then
`replayed`. `ChangeModel` records a reset, adopts the new model's format
and clears effort and thinking because those settings belong to the previous
model. With `effort` alone it keeps the model. `default` returns the choice to
the model. Core refuses a setting that the connection is known not to accept.
`status` and `model_changed` name the model and effort of the next request, and
leave `effort` out while the model decides. A fork retains account affinity.

`window` is the number of tokens that model can hold, and is absent when Core does
not know it. The `tally` in `status` totals this session's own calls up to the
`usage` with the sequence `through`. Add later `usage` events that have no
`parent` and are not `rejected`. `context` is the size of the conversation after
the latest call. The share of input that came from the cache is
`read / (read + plain + written)`.
With `--interactive`, `cost_usd` in `usage` is what the provider charged for that call, and is absent if it
did not say. `cost` in the `tally` adds these up in billionths of a dollar as `nanos`. A
call without a charge counts at the list price of its model, and `estimated` is then
true. `partial` says that a call of a model without a known price is missing. Without
any known price there is no `cost`.

`Models` lists what `ChangeModel` can choose from, without starting a run. The
answer can take a few seconds and arrive after later events. The `active` route
comes first, then every other provider signed in on this computer. Send the
`provider` of a route with `ChangeModel` to use one of its models. Without
`provider`, a name that only one maker uses, such as `claude-opus-5-6`, finds its own
provider, and any other name stays on the active route. `claude:NAME` works too.
`gateway` names the HTTP gateway. `state` is absent for a route that is ready,
`limit_reached` with `resets_ms` if known, `sign_in_needed`, or `no_client` when the
official client is missing. A session whose `PSYCHE_GATEWAY` the person set keeps to
that gateway. It names each other route with the `setting` that starts a new session
on it, without `models`. `source` is `listed` when the provider or its official client
gave the names, `known` for published names that the account may lack, and
`unlisted` when only configured names are there. An HTTP gateway gets one
`GET /v1/models` with its own key and nothing of the conversation. `efforts` leaves
out the levels that Core or the list rules out.

`Debug` returns what the background engines are doing, without reading the
conversation. An engine that is off is absent. `state` is `running`, `idle`,
`waiting` when the engine will try again, or `stopped` when it starts no more
work in this process. `reason` says why it waits or stopped. `done` counts finished
steps since the process opened. `pending` counts turns that Atropos has not
caught up with. `latest` is the engine's latest model call. `advisory` is one line
about engines that failed several times in a row or gave up on their last steps. It
is absent while there are none. `Status` and `Debug`
leave an open `forget_question` standing.

`Spaces` returns every space of this agent that was not forgotten. `state` is
`watching`, `running`, `finished`, `stopped`, or `resting` for a watch that goes on
once a conversation opens in its `folder`.

`Shorten` replaces the conversation with the given `words`. `Compact` has the
model write that summary instead, with `focus` as a hint. It takes effect when
the next message arrives in this process, and `shortened` follows. If there is
nothing to summarize, the message is answered as usual. `Shorten`, or a turn that
stops before the summary is done, withdraws the request.

`advice` tells the person that something in the run deserves a second look: an answer
that claims work no tool result shows, that only announces work or that breaks a rule
the person approved, a call that fails again unchanged, a turn that
ended early, or a summary over an action with an unknown outcome. Rules on this computer
write it, and a [dedicated judge](../../crates/model/README.md#dedicated-judgments) or OMP Pass also reads each
answer, so a line can follow `done`. With such a judge, a line can also suggest another effort for
messages like this one, or another role or effort for children like the one that just started.
Only a line about the next answers names that effort in `effort` too, so a screen can show it in its own
place instead of the whole `text`. A one-shot run waits up to two seconds for it and
shows it on stderr. It holds back no call, changes no answer and needs no reply. It is not
stored, so `Replay` leaves it out.

### Corrections

`PSYCHE_ADAPTATION=off` turns these requests off. `Correct` saves a one-line `change`
that the person made in the message `seq`. The client supplies its kind. It applies to the
current case, which `SetCase` names by `task`, `case` and `recipient` while idle.
The recipient defaults to the person. Without `SetCase` the session is its own
case. Set `origin` to `copy`, `quote` or `relay` for words the person did not
newly write. Core treats a change found only in `>` lines as a quote. These
never count as another case.

Every request answers with `rules`. A rule is `case_only` until original
corrections stand in enough separate cases, then `proposed`. Only
`DecideRule` with `approve` makes it apply to other cases of the same task and
recipient. A `method` can be approved again for another `recipient`. No other
kind can. `suspend` holds a conflicting rule and `resume` returns it to its
undecided state. A `tone` rule holds for that agent in every project, a `method` for all
agents of the project, and any other kind for that agent in that project. `version` counts
the changes to an approved rule. `withdraw` erases the rule and its corrections, or ends the
approval of the named other recipient. Changes apply from the next message,
also after shortening or reopening. Forgetting the message erases its
corrections, but not a rule that the person approved.

Core also keeps a lasting correction the person says in a `prompt` or `words`,
such as "From now on, use commas", with the kind `ambiguous`. A `rules` event with
the request's `id` then follows `accepted`. Its state is `lasting`: it applies to
every case of the same task and recipient, also in later sessions, until it is
withdrawn. `Correct` for the same message replaces it and stays `lasting`. A request
for one time only is not kept, and `Correct` refuses one. Corrections that differ
only in politeness or framing share one rule, which shows the latest wording. A
judge can later join two others that ask for the same thing. A proposed rule can carry `advice` from a judge: `supported`, `conflict` or
`hold`. Show it beside the proposal. It changes no state.

If the next message after a `use_kit` call says that it was the wrong kind of work, a
judge notices it after the turn and later messages in the same case carry a hint. It
is no rule, so it sends no event and `rules` leaves it out.

A judge also reads every message of the person after its turn. A correction, the
end of a rule or a yes in any wording then changes the rules without a request of
its own, so it sends no event. Ask for `rules` to see the current state.

### Open decisions

These requests need `PSYCHE_DECISIONS=on`. `Undecided` marks the message `seq` as
an open decision or, without `seq` and `text`, only lists them. A
`decision_question` can follow `ready` for one whose review is due. `Decide`
answers with `confirm`, `keep_deferred` or `discard`, or with `pin` to keep the
decision open past the 365 days after which it lapses. Both requests answer with
`undecided`, which lists what is still open in this folder.

### Contacts

`Promise` and `Contacts` work unless `PSYCHE_CONTACTS` is `off`. `CheckIn` and `Offer`
need a policy in it that allows them. All agents of a product share one room
per person. `Contacts` reads it or changes its preference: `open`,
`notifications_off`, `quiet` or `stopped`. Every value except `open` cancels
the waiting check-ins for good. A direct request in English or Korean does the
same before the message is sent and adds a `contacts` event. "Stop checking in"
sets `stopped` and "Don't bother me" sets `quiet`, unless it is already `stopped`.

`Promise` saves an obligation the host has already accepted. Reuse the same
`promise` ID when retrying. From `due_ms` it produces one `report`, whatever
the limits and the preference. `notify` is always true, because Psyche has no mute
of its own: silence belongs to the device or the messenger. A report that the agent promised in its answer for a clear time is booked in
the same way, once, and the person cancels it in plain words. A `promise_booked`
event then says what was booked and where it will arrive. `arrives` is `origin` for the
messenger chat that the session belongs to, `home` for the home chat of `psyche
telegram`, or `conversation` for an open conversation or else the next one. Work
that the agent promised can also have `here_or_home`: this conversation, or the home
chat if this one is closed then. A
messenger gateway names its chat in `PSYCHE_ORIGIN`, and a session with an origin
leaves its reports to that gateway. `report` counts as delivered once it was written to
the output. `reports` in `contacts` lists every report in the room.

Work that the agent promised, such as "I'll check the build and report back in 20
minutes", ends in no `report`. When it is due, `promise_started` names it and a run
follows whose `accepted` has the `id` 0, because no request asked for it. That run has
the permissions of its conversation, and its events are those of any other run. A
`Prompt` sent before you read that `accepted` joins the run. The turn starts once. If
it was cut off and its session does not go on with it, one `report` says that nobody
can tell how far the work came, and it is not repeated. A `Promise` from the host
always stays a `report`.

`CheckIn` waits for a suitable moment and then produces one `check_in` with the
sending agent's own words. The optional `activity` says what the host sees the
person doing. Only the judge reads it, together with its age. It expires after one window. One that will never be
sent ends in `check_in_dropped` in the process that dropped it. Its `reason` is
`contact_closed`, `expired`, `excluded`, `judgment_unavailable` or the judge's
reason: `intentional` if it chose silence, or `abstained` if it was unsure or saw
no welcome for the message. To test the timing of outreach, send `check_in` with
an `activity` in a new `rpc` session. `check_in` means speak and
`check_in_dropped` means hold, with its reason. `text` is null if an exclusion covers it now. Log it rather than
retrying it. `Offer` shows a
`draft` of one exact edit in a file of the session directory. Show it once and
keep no copy. Nothing is written, and applying it needs an ordinary action
with its own permission. `held` explains why a request was not presented:
`check_ins_off`, `contact_closed`, `quiet_hours`, `limit`, `not_allowed`, `no_draft` or
the judge's reason, or `judgment_unavailable` if nobody answered. A file version is offered at most once.

## Events

The following are examples of the `Event` variants, including alternative
endings. `Prompt` and `Words` get `accepted` with the request `id`. Multiple
requests can refer to one run. Join text chunks without adding spaces.
Match concurrent tool starts and ends by `call`. Each `tool_ended` names
the `tool` even when policy blocks it before `tool_started`.
`about` in `tool_started` names the file, command or task in at most 48 characters
for a status line. It leaves out environment values and anything that could be a
credential, and is absent when there is nothing to name. `looks` is true for a call
that only looks with a tool that can also act, such as `browser`. `called` names the tool
of an external server behind `call_tool`. For `work_list` it is the
first open item, such as `2/4 Check the page`. `list` is then the whole list the
model proposed, each item with its `text`, whether it is `done` and the `evidence`
the model gave. The list stands once its `tool_ended` says `done`. `list` in `history`
is the list that still stands when a session opens again, and is absent when
nothing is open.
`progress` carries what the model said beside the tools it called, once that turn
is recorded. It never holds reasoning and is no part of the answer in `done`, so
show it apart and drop any `text` streamed before it. Answer text itself arrives
only when the run has ended safely. With `--interactive` it arrives as it is written
instead. Only `done` then makes it an answer. After `retrying`, drop the `text` of
that run, because the model is asked again. If the run ends with `stopped` or `error`,
mark what was shown as unfinished.
`session_title` also comes only with `--interactive`: after `ready` if the conversation has
a title or a first message, with the first message, and once more when a background
model has worded it. An empty `title` means that the message behind it was withdrawn and
none is left.
`placed` names a message that arrived during the run and that the next model
request now carries. Until then it waits. `child_started` and `child_ended`
frame each delegated worker, matched by `call` with the tool call that asked for
it. `child_activity` names the tool the worker is using, or none while it
thinks. It is not stored, so `Replay` leaves it out. `session` in `child_ended`
names the child's own session. Several calls can continue the same one.
`model` in `child_started` names the child's model if it is not the
conversation's own.
`tool_progress` is a look at a command that still runs, sent when it changes and
at most twice a second. `lines` holds the last one or two lines it printed,
short and without terminal control. `quiet` counts whole seconds without output
and appears after 30 of them. `task_started` tells that a command goes on in the
background, and `task_ended` with the same `task` that it has ended. Both also come
between runs, and closing the session ends the command. None of these is stored. The journal stores
the full final result unchanged with
the bounds of the view sent to the model. The model gets at most 48 KiB of one
result and a note of how many bytes were left out.

Every `permission` question includes `reason`, `proposed` and `reversible`. The question's
`seq` identifies its journal entry. `proposed` is the journal sequence of the
act's first proposal and stays the same across revisions and questions.

Core sets `reversible` from the proposed tool and arguments. The model has no
say in it. It is `true` only for a first attempt at an exact `edit` whose
every `newText` is nonempty and absent from the others, because swapping each
pair then gives an inverse edit. Deletions, more than 100 changes, other tools
and every retry after an unknown outcome are `false`. Treat a missing field as
`false`. `true` grants nothing and does not promise that an undo will succeed.
Core does not read the file to decide. The inverse edit needs its own permission
and fails if the file changed or a match is not unique. Start every question
on Refuse, whatever the value.

- `reason: "permission"` asks whether the tool may perform the action.
- `reason: "unknown"` means the earlier attempt may already have succeeded.
  Choosing `allow: true` asks to review a retry. It grants no permission.
- `reason: "retry_permission"` asks for fresh permission for that exact retry.
  Warn the user that the action could happen twice, including after a restart.
  Use `allow: false` at either question to skip the retry. Unattended clients
  must decline both questions.

History omits model-only notes and withdrawn lines. Discard cached history
and replay after withdrawal. See [withdrawal scope](README.md#what-withdrawal-covers).

```jsonl
{"type":"ready","version":1,"session":"s1","resumed":false}
{"type":"session_title","title":"Read the guide"}
{"type":"accepted","id":1,"run":"r1","message":"m1"}
{"type":"taken_back","id":2}
{"type":"text","run":"r1","text":"Reading…\n"}
{"type":"progress","seq":19,"run":"r1","text":"The guide first, then the build steps."}
{"type":"tool_started","seq":20,"run":"r1","call":"c1","tool":"read"}
{"type":"tool_started","seq":20,"run":"r1","call":"c1","tool":"shell","about":"node --test"}
{"type":"tool_progress","run":"r1","call":"c6","lines":["Compiling core","Compiling app"]}
{"type":"tool_progress","run":"r1","call":"c6","lines":["Compiling app"],"quiet":30}
{"type":"task_started","task":"task-31"}
{"type":"task_ended","task":"task-31","outcome":"done"}
{"type":"tool_ended","seq":21,"run":"r1","call":"c1","tool":"read","outcome":"done"}
{"type":"permission","seq":22,"reason":"permission","proposed":19,"run":"r1","act":2,"revision":1,"permission":"p1","call":"c2","tool":"write","arguments":"{\"file\":\"notes.txt\"}","reversible":false}
{"type":"permission","seq":42,"reason":"unknown","proposed":34,"run":"r2","act":1,"revision":1,"permission":"p2","call":"c3","tool":"write","arguments":"{\"file\":\"notes.txt\"}","reversible":false}
{"type":"decision","id":6,"taken":true}
{"type":"permission","seq":52,"reason":"permission","proposed":51,"run":"r3","act":1,"revision":1,"permission":"p3","call":"c4","tool":"edit","arguments":"{\"path\":\"notes.txt\",\"edits\":[{\"oldText\":\"draft\",\"newText\":\"original\"}]}","reversible":true}
{"type":"decision","id":14,"taken":true,"refusal_reason":"Keep my draft."}
{"type":"permission_closed","seq":23,"run":"r1","act":2,"revision":1,"permission":"p1"}
{"type":"tool_ended","seq":24,"run":"r1","call":"c2","tool":"write","outcome":"blocked"}
{"type":"retrying","run":"r1","after_ms":500,"reason":"unavailable"}
{"type":"status","id":7,"run":"r1","model":"example","effort":"high"}
{"type":"status","id":7,"run":null,"model":"example","window":200000,"tally":{"through":26,"context":16100,"plain":2300,"read":13700,"written":0,"output":410,"cost":{"nanos":21000000,"estimated":true}}}
{"type":"placed","seq":28,"run":"r1","message":"m2"}
{"type":"child_started","seq":29,"run":"r1","call":"c5","name":"counter","task":"Count the jars"}
{"type":"child_activity","run":"r1","call":"c5","tool":"read"}
{"type":"child_activity","run":"r1","call":"c5"}
{"type":"child_ended","seq":33,"run":"r1","call":"c5","name":"counter","session":"child-counter-0f3a91c2","outcome":"done"}
{"type":"debug","id":34,"moirai":{"state":"running","model":"example","done":3,"pending":1,"latest":{"model":"example","step":"Reading a turn for memories","ended_ms":1700000000400,"input":900,"output":40}},"pieria":{"rules":2,"proposed":1,"failures":3,"reason":"the model did not answer in time"},"cradle":{"state":"waiting","reason":"The model is unavailable.","model":"example","done":0,"folder":"/work/quay","active":2,"recent":"The ferry timetable changed."}}
{"type":"spaces","id":41,"spaces":[{"id":"review-1a2b3c4d","title":"The notice","kind":"review","reality":"hypothetical","state":"finished","opened_by":"judge","always_on":false,"latest":"Give notice on the 15th.","latest_ms":1700000000400}]}
{"type":"history","id":8,"messages":[{"seq":2,"role":"user","text":"Read the guide."}]}
{"type":"forget_question","id":12,"matches":[2,8],"proposed":8}
{"type":"forget_cancelled","id":13}
{"type":"forgotten","id":14,"seq":2,"scope":"Withdrawn from this journal and linked memories. Independent records and world events remain, and a reply can still describe it in other words. External files, prior deliveries and backup copies are outside this deletion."}
{"type":"shortened","seq":25,"reason":"requested"}
{"type":"advice","run":"r1","text":"The model reached its output limit, so the answer is incomplete. Send a message to go on."}
{"type":"advice","run":"r1","text":"Effort `low` may suit a message like this better than `high`. Nothing was changed. /effort low changes it for the next answers.","effort":"low"}
{"type":"still_running","id":5,"run":"r1","calls":["c3"]}
{"type":"replayed","id":11}
{"type":"models","id":35,"routes":[{"name":"ChatGPT subscription","provider":"chatgpt","active":true,"source":"listed","models":[{"id":"example","window":200000,"efforts":["low","medium","high"]}]},{"name":"Claude subscription","provider":"claude","active":false,"state":"limit_reached","resets_ms":1700000000000,"source":"known","models":[{"id":"claude-opus-5-6","window":200000,"efforts":["low","medium","high"]}]}]}
{"type":"models","id":37,"routes":[{"name":"ChatGPT subscription","provider":"chatgpt","active":true,"source":"listed","models":[]},{"name":"Claude subscription","active":false,"source":"unlisted","setting":"PSYCHE_GATEWAY=claude-subscription","models":[]}]}
{"type":"model_changed","id":12,"model":"example"}
{"type":"model_changed","id":32,"model":"example","effort":"high","window":200000}
{"type":"model_changed","id":36,"model":"example","provider":"claude","window":200000}
{"type":"compact_planned","id":33}
{"type":"closed","id":10}
{"type":"mode","id":24,"mode":"plan"}
{"type":"person_input","id":41}
{"type":"skills","id":25,"skills":[{"name":"tdd","about":"Drive a change with a failing test.","project":false}],"skipped":0}
{"type":"skill_added","id":26,"skill":"tdd"}
{"type":"skill_added","id":26,"skill":"deploy","project":true}
{"type":"map","id":29,"ok":true,"text":"The design map is valid: 3 cards, 12 decisions, 1 evidence files."}
{"type":"goal","id":36,"ok":true,"text":"No goal is open in this project. Start one with /goal open NAME CARD... for cards of the design map.\n"}
{"type":"usage","seq":26,"run":"r1","request":1,"attempt":1,"rejected":false,"model":"example","used":null,"format":"openai-responses","account":null,"sent_ms":1700000000000,"first_ms":1700000000150,"ended_ms":1700000000400,"front_length":4100,"front":"abc","reset":null,"plain":64,"read":0,"written":1024,"output":8,"miss":"first","cost_usd":"0.0031"}
{"type":"usage","session":"s1-child","parent":"s1","seq":5,"run":"1","request":1,"attempt":1,"rejected":false,"model":"example","used":null,"format":"openai-responses","account":null,"sent_ms":1700000000000,"first_ms":1700000000150,"ended_ms":1700000000400,"front_length":4100,"front":"abc","reset":null,"plain":64,"read":0,"written":1024,"output":8,"miss":"first"}
{"type":"answered","run":"r1","before":"m2","text":"The guide has three parts."}
{"type":"done","seq":27,"run":"r1","answer":"Build steps follow."}
{"type":"stopped","seq":27,"run":"r1"}
{"type":"error","id":2,"run":null,"code":"invalid","cause":"No matching question."}
{"type":"rules","id":18,"task":"invoices","case":"march","recipient":"sam","rules":[{"rule":"1f0c2a9b","task":"invoices","recipient":"sam","kind":"method","change":"Put commas in every total.","cases":2,"state":"approved","applies":true}]}
{"type":"contacts","id":19,"preference":"notifications_off","waiting":0,"promised":1,"reports":[]}
{"type":"rules","id":18,"task":"invoices","case":"april","recipient":"sam","rules":[{"rule":"1f0c2a9b","task":"invoices","recipient":"sam","kind":"method","change":"Put commas in every total.","cases":2,"state":"proposed","applies":false,"advice":"supported"}]}
{"type":"undecided","id":23,"decisions":[{"decision":"5b1e09c4","text":"Which bank to use","review_due_ms":1700000000000}]}
{"type":"decision_question","decision":"5b1e09c4","text":"Which bank to use","options":["confirm","keep_deferred","discard"]}
{"type":"check_in","agent":"core","text":"How did the review go?"}
{"type":"check_in_dropped","agent":"core","reason":"judgment_unavailable","text":"How did the review go?"}
{"type":"promise_booked","promise":"said-1","agent":"core","due_ms":1700000000000,"text":"I'll remind you in 20 minutes.","arrives":"conversation"}
{"type":"promise_started","promise":"said-2","agent":"core","due_ms":1700000000000,"text":"I'll check the build and report back in 20 minutes."}
{"type":"report","promise":"backup-1","agent":"core","due_ms":1700000000000,"text":"The backup finished.","notify":true}
{"type":"offer","id":22,"agent":"core","path":"plan.txt","original":"Meet on Friday","draft":"Meet on Monday"}
{"type":"held","id":22,"reason":"limit"}
```

`answered` precedes `done` when a run finished an answer and then read the
message `before`. `done` carries only the last answer.

`done`, `stopped` or an error with a `run` ends that run exactly once.
An error without a run rejects a request. `id` is null when unreadable.
The code `model_unavailable` ends the run because the model cannot answer, for
example at the limit of a subscription. The session stays open for another
message, `change_model` or `close`. After `module_unavailable` the process ends.
`endless_failures` ends a run whose last 50 steps all failed. The session stays open too.
On EOF let accepted work finish. A pending question stays unanswered.

A `usage` event with `request` 0 is a summary prepared beside the conversation.
It can come at any point of a turn. Its tokens count, but it says nothing about
the size of the conversation.

A `usage` event with `session` and `parent` belongs to a call of the delegated
session named by `session`. Its `seq` and `run` are positions in that session's
journal, as in `cache --jsonl`, so do not use them as a `Replay` cursor. Events
without these fields describe the session itself. Add both to count all model
calls of a turn. `Replay` returns only this session's own events.

`set_mode` and `use_skill` need an idle session. A session that plans sends
`mode` with `id` 0 right after `ready`. In plan mode Core blocks every tool
that is not a read or a web lookup, without a `permission` question. `delegate`
can still start a child unless it asks for `edit` or a tool that changes
something, and the child gets the same limits. `skills` lists what the person can ask for. `project` marks a skill from the working
folder, which replaces a bundled one of the same name. `skipped` counts folders
there without a valid one. `left_out` then names each `folder` and says `why`.
Send `use_skill` only for a name the person chose.
With `text` it sends that message once the skill is in, and `accepted` follows
as for a `prompt`. `dw`, `du` and `dc` also turn on plan mode and the bundled
`dg` ends it. Their old names `fw`, `fu`, `fc` and `fg` do the same. Each can end with `sw` or `vs`, such as `dwsw`, which
also loads `swarm` or `arena`. `skill_added` then repeats that name, and
`project` is true if either page came from the working folder. A `mode` event with the same `id` follows when it changed.

Send `person_input` when your client shows a page or a window of the agent and the
person types, clicks or moves the pointer there. An act that is under way ends at once,
also in the middle of a run, and for two seconds the agent gets no keyboard. The answer
repeats the `id`. The app for the [desktop](README.md#accounts-screens-a-browser-and-the-desktop)
notices the person by itself.

`map` works on `.design-map/` in the working folder. `status` and `check` can
run at any time. `brief` and `record` add to the conversation, so they need an
idle session. `record` takes the decision as JSON or the path of a file in the
folder. Send it only for a decision the person made. `ok` is false when there
is no valid map or the request was refused, and nothing was recorded unless the
text names a file to finish. T3 sessions refuse all of these.

`goal` keeps the [goals of the project](README.md#open-a-goal). `status` can run
at any time. `open`, `begin`, `done`, `skip`, `again`, `accept` and `close` need an
idle session, and tell the model what changed. Send them only for the person. `open`
takes `name` and optionally `goal`, `cards`, `method` or `steps`, `scope` and
`stop`. An entry of `steps` may name up to two `skills`. `done` takes `run`,
`files`, `seen` and `receipt`. `close` takes `goal` and optionally `reason`, and
ends a goal that is not finished. `ok` is false when
nothing was recorded, and the text says why.

`delegate` takes `name`, `task`, optional relative `folder` and optional
`tools`. Omitting `tools` inherits the parent's file, web and shell catalog.
An empty array grants no tools. `mode` narrows the worker to reads with
`read_only` or requires a tool that changes something with `edit`. `role`
describes its part. `model` and `effort` are hints. Core follows a model of
`PSYCHE_CALL_KINDS` or of a subscription signed in on this computer, by its name
or as `connection/model`. Otherwise it keeps the parent's settings and the
result ends with a `[model fallback: ...]` line that gives the reason. A child cannot delegate, use memory tools
or ask for permission. With `PSYCHE_APPROVALS=every` a child in `chat` and `rpc`
can only read and answer, and writing or running commands requires `run` with
`--allow` for both `delegate` and the requested tool. Immediate words leave the child running. Stop
applies to the parent and its children. Resume through the parent.

With `background: true`, `delegate` lets the parent work on while the child
does, and `shell` answers at once with a task id while its command goes on. The
call starts and ends as any other and needs the same permission. The model reads
such work with `task_output` and ends it with `task_stop`. A command in the
background outlives its run. It ends with `stop`, with the session, or when
plan mode comes on.

`sessions --jsonl` emits one object per session, latest first. `number` is what
`psyche resume` accepts. `about` is the first line the person wrote and has not
withdrawn, and null before that. `folder` is where the session opened.

`cache --jsonl` emits one `usage` object per conversation attempt with
`session` set to the session ID and `engine` set to null. Without a session
selector it lists all local conversations and their children followed by private attempts
from the local person's engine receipt files. Engine rows have `engine`
set to `moirai`, `cradle` or `pieria` and `session`, `seq` and `run` set to null.
The `pieria` rows are judgments of the background model, such as whether a
check-in fits. Each has its own `step`, and its `fence` is 0.
Child rows have the child's `session`, its `parent` ID and a null `engine`.
Selecting a parent includes its child rows and excludes engine attempts.
`step` and `fence` identify the claim. `claim_attempt` numbers sends within
that claim, while `attempt` numbers sends within one request. A process
killed during a send leaves no row for that send. Damaged lines are
skipped and counted on stderr. Conversation rows retain their
journal `seq` and `run`. A provider can report counts even when it refuses
a request before processing it. These attempts have `rejected: true` and
count separately from token totals and misses.
`sent_ms`, `first_ms`
and `ended_ms` are Unix milliseconds. `first_ms` is null when no piece came. Only a gap
over one hour permits `expired`. A five-to-sixty minute gap alone leaves
the reason `unknown`. `front` is the fingerprint of the request prefix.
`front_length` counts bytes without cache marks. `model` was requested,
`used` actually answered. `plain`, `read`, `written` and `output` count
tokens. Missing measurements are null. `miss` preserves the recorded string
or null. The current model encoder reports
`first`, `compaction`, `model_changed`, `withdrawn`, `account_changed`,
`expired`, `prefix_changed`, `unknown`.
`reset` is null or `shortened`, `model_changed`, `withdrawn`.
Tool outcomes are `done`, `failed`, `blocked`, `cut` and `unknown`.

## Sources

The [pi RPC types](https://github.com/earendil-works/pi/blob/99807607b652a36197568751315ed14405b5c9d4/packages/coding-agent/src/modes/rpc/rpc-types.ts)
informed request correlation and the two midway choices. The inherited
frames of the earlier runtime informed stream boundaries,
usage and stop confirmation. Psyche Core adds explicit permission decisions.
No code was copied.

## T3 Code

Run either command as a child of one trusted client in the approved
working directory. Install both binaries as in the [README](README.md).
Set the same gateway and model variables as for chat.
Core does not mask text, so never put a credential in a prompt, request ID
or progress token. If the project holds the home directory or the
executables, tools cannot change the programs or reach the records. Use a
separate home per trust domain.

Both commands read UTF-8 JSON-RPC 2.0 on stdin and flush one JSON object
per line on stdout. Keep input lines within 1 MiB including LF. Drain
stdout while sending requests. Use distinct request IDs. Each process
holds up to 16 sessions with one turn per session. Closing stdin revokes
pending permissions and stops active work before exit. Keep the returned
session IDs private. To resume after exit, use the same working directory,
home, product and agent. A new directory at the same path has a different
identity. Bridge journals live under the home directory in a separate
workspace-specific store. Chat journals, automatic folder guides, memory
recall and world simulation stay out of the bridge.

### Agent Client Protocol

Launch `psyche t3 acp`. This is a text subset of [ACP v1](https://agentclientprotocol.com/protocol/v1/prompt-turn).
Send each request after the preceding response. Replace the example
directory with the absolute launch path and S with the returned session ID. A path
through a symbolic link to the launch directory works too.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}
{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/work/project","mcpServers":[]}}
{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"S","prompt":[{"type":"text","text":"Read notes.txt."}]}}
```

A prompt can also mention files as `resource_link` or `resource` blocks. The agent reads
each as a link with the plain path of a local file, followed by the text that a `resource`
holds. Images and audio are refused.

Read agent_message_chunk updates until the prompt returns
end_turn. To interrupt, send the notification below during the turn.
Wait for cancelled on the prompt. An error or a broken pipe leaves
termination unconfirmed. On restart, use the load request in place of
new. It replays visible user and assistant text and settles any unfinished
turn before returning. If history is unavailable, the load fails and
releases the session for retry.

Psyche accepts the MCP servers a client lists in `mcpServers`, as T3 Code always
does, but never starts or calls them. It names them under
`psyche/unconnectedMcpServers` in the `_meta` of the result and reads nothing else
of them, so their tools are missing and their credentials go nowhere.

```jsonl
{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"S"}}
{"jsonrpc":"2.0","id":4,"method":"session/load","params":{"sessionId":"S","cwd":"/work/project","mcpServers":[]}}
```

### Model Context Protocol

Launch `psyche t3 mcp`. In the [2025-06-18 protocol](https://modelcontextprotocol.io/specification/2025-06-18),
advertise elicitation only when a person can answer. To resume, supply
sessionId in the open arguments. Read the session ID from structuredContent.
A recovered turn also returns its answer there, and `notice` lists a message
removal that is not finished. Supply a progress token on either
`psyche_open` or `psyche_prompt` to receive text as a turn runs.
Use a distinct token for each pending call. Core rejects a duplicate
before starting or resuming work. The final tool result contains the answer.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"client","version":"1"},"capabilities":{"elicitation":{}}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"psyche_open","arguments":{}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"psyche_prompt","arguments":{"sessionId":"S","text":"Read notes.txt."},"_meta":{"progressToken":4}}}
```

To interrupt request 4, send
`{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}`.
Discard its result. Core suppresses the cancelled response and keeps
the session busy until the turn ends. Other sessions remain available.
If Core stops a prompt or recovery without client cancellation, the caller
receives an error. A failed recovery releases the session for retry.

### Message withdrawal

Both profiles accept a prompt such as `Forget message 17`. Core resolves it
locally. A sentence about a topic, such as `Forget what I told you about my
locker number`, is an ordinary prompt: the model finds and deletes the messages. The reply appears as ACP agent text or MCP tool
content, with details in the final result's `_meta["psyche/withdrawal"]`.
The client should display the reply and discard cached copies of withdrawn
messages. The response never includes the matching message bodies.

- `forget_question` lists matching message numbers in `matches`. If
  `proposed` is a number, the next prompt in this session can be `yes` to
  withdraw that whole message or `no` to cancel. If it is null, specify
  the number or the file again. To select a number directly, send `Forget message N`.
- `forget_cancelled` leaves the messages in place.
- Only `forgotten` confirms withdrawal. It identifies the message in `seq`
  and describes the limits in `scope`. If the bridge reports an unconfirmed
  withdrawal, check history before retrying.

### Decisions

Calls run without a question, except one that would wipe the computer, a home
folder or a disk. With `PSYCHE_APPROVALS=every` Core asks for each edit, write
and command. The client then displays the exact
tool and arguments from session/request_permission or elicitation/create.
Answer with the server's fresh request ID in place of Q. The examples
allow one ACP action and decline one MCP action.

```jsonl
{"jsonrpc":"2.0","id":"Q","result":{"outcome":{"outcome":"selected","optionId":"allow"}}}
{"jsonrpc":"2.0","id":"Q","result":{"action":"decline"}}
```

Use optionId deny to refuse in ACP. In MCP approval requires action
accept and content `{"decision":"allow"}`. The form offers `allow` and `deny`
as choices, because T3 Code turns its Approve button into the choice named
`allow` and cancels a form it cannot fill in. Without elicitation Core refuses
the action. Unknown outcomes require a separate retry decision. A reply
cannot replace arguments, grant future permission or delegate further. Revocation and directory identity are checked again
at release. An interrupted action may already have taken effect.
Verify it before retrying. The [process tests](tests/t3.rs) exercise
both protocols against a scripted gateway. [Issue #335](https://github.com/thisisjun786/psyche/issues/335)
tracks launch, consent, cancellation and resume in T3 Desktop separately
from these tests and the [isolated worker tests](tests/t3_worker.rs).
