<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Psyche Core

Psyche Core fills the **Core Slot**. The `psys` package dispatches commands,
registers each **Plug** at its **Outlet** and provides the [JSONL protocol](PROTOCOL.md).

The [assembly kit](../../crates/kit/README.md) supplies the privacy exclusions, engine
supervision and withdrawal, so another core can use them too.
This directory holds the commands, the terminal, T3 and the presets.

Icarus runs the session. The `--engines` option selects Lachesis (instructions),
Atropos (memory) and Clotho (daily life). Type their names in lower case.
They were called `Pieria`, `Moirai` and `Cradle` ([names](../../docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#the-names)). The older names still work in lower case, and records keep them. The [module map](../../docs/development/modules.md)
also covers Mnemosyne (storage), Themis (methods) and Rhea (the model gateway).
See the [licence](../../LICENSE).
From the repository root, use the pinned Rust toolchain to install and
start the command interface. Put Cargo's install directory on your `PATH`.

```sh
cargo install --locked --path crates/tools && cargo install --locked --path apps/psyche-core && psyche --help
```

This also installs `psys`, a short name that starts the `psyche` beside it.
You can also install the published alpha from crates.io, by its exact
version, because Cargo never picks an alpha by itself:
`cargo install --locked psys@0.0.1-alpha.1 psys-tools@0.0.1-alpha.1`.

To pack everything in one folder, with PostgreSQL and the notices, see
[Archives](../../scripts/release/README.md).

Keep `psyche`, `psyche-worker` and [`psyche-terminal`](../../terminal/README.md)
together. Once installed, the bundled product needs no checkout, Psyche
account or database server. You can start in any folder except the sessions
directory itself. In one that holds Psyche, such as your home folder, the agent's
file tools cannot change Psyche's programs or read its sessions, sign-ins and
database. On macOS, and on Linux systems that allow it, neither can its shell.
Some commands, such as `sudo`, then fail there. See
[kept paths](../../crates/tools/README.md#kept-paths).

Go to a project folder and start a coding session:

```sh
psyche login chatgpt    # or: psyche login claude
psyche
```

`psyche` alone opens the [full screen](../../terminal/README.md) on the current
folder with a new conversation. To go back to an earlier one, press F1, F2 or F3
on the start screen, type `/resume`, or start with `psyche resume`. `psyche chat`
starts a new line-by-line conversation. Records stay in `PSYCHE_HOME`, by
default `$HOME/.psyche`.

Without gateway settings, Psyche uses the sign-in it finds on this computer:
Antigravity first, with `gemini-4-neon` at `high` effort, then ChatGPT, then Claude.
If nobody is signed in, the key of an [OMP Pass](#omp-pass) or of
[CoralBricks](#coralbricks) is enough. A new conversation passes over one whose accounts
are all known to be at their limit, and `/new` looks again. An earlier
conversation keeps its provider, and a model you chose stays with the provider
that has it. `psyche accounts` lists every sign-in it finds, and `/model`
[moves a conversation](../../model-gateway/README.md#change-the-provider-in-a-conversation)
between them. `PSYCHE_GATEWAY` keeps to one, and `PSYCHE_MODEL` replaces the
model. For a compatible external gateway, set `ICARUS_BASE_URL`,
`ICARUS_API_KEY`, `PSYCHE_MODEL` and a [request format](#model-settings). Also set
`PSYCHE_BACKGROUND_MODEL` to a small model of that gateway. Memory and other
background work use it, and otherwise ask for `deepseek-flash-latest`, which your
gateway may not have. `psyche doctor` checks this.
Missing required settings cause exit 3. For the built-in gateway, see
[Rhea](../../model-gateway/README.md). `psyche --version` works without
settings. `sessions`, `cache` and `fork` work offline.

Run the library and integration tests from the repository root.

```sh
cargo test --locked -p psys
```

The integration tests use the file journal and both request encoders.
The scripted tests run without gateway credentials. To exercise just
the standalone installation layout, approvals, restart, memory and usage
receipts against the local mock gateway, run
`cargo test --locked -p psys --test stop_work standalone`.

## Connect T3 Code

Launch `psyche t3 acp` as a text agent or `psyche t3 mcp` as a tool server
in the approved project folder. See the [stdio handshake, permissions and
recovery examples](PROTOCOL.md#t3-code). For the other direction, `psyche t3 review TASK`
and `psyche t3 patch TASK` let the T3 Code of a Linux computer
[work on a copy of the folder](T3-WORKER.md) and print its checked report or patch.
The two interfaces run independently.

## Work from Telegram

`psyche telegram` lets you work on the current folder from your phone.

1. Create a bot with [@BotFather](https://core.telegram.org/bots/features#botfather)
   and store its token with `psyche key set telegram`. If the computer has no
   keychain, set `PSYCHE_TELEGRAM_TOKEN` instead.
2. Find your numeric Telegram user ID, for example with a bot such as @userinfobot.
3. Start the gateway in a project folder and write to your bot:

```sh
psyche telegram --allow-user 123456789
```

The gateway does not start without an allowed user. `PSYCHE_TELEGRAM_ALLOW` works
in place of the option, and commas separate several IDs. An allowed user can do
what you can do in `psyche chat`. Everyone else gets no reaction, but members of a
group can read the answers there. Telegram stores the messages of a bot on its
servers, and they are not end-to-end encrypted.

Every private chat, group and forum topic has its own session. In a group the agent
reads each message with the sender's name and user ID, so several allowed users never
read as one person. Memory keeps what each of them said under that name. It takes the
words as yours only if you are the only allowed user. With several, the agent reads that
name in private chats too. In a group outside a topic, mention the bot, reply to it or write `/command@your_bot`. A message that you
forward keeps the name of whoever first wrote it, and memory never takes it as
yours. A command in it is only read. The sessions are
ordinary ones: `psyche resume ID` continues them on the computer. `/resume ID` does
the reverse and keeps the session's own folder. Only one program can hold a session.
The gateway lets go of it after 10 quiet minutes, or as `--idle-minutes N` says. A command
that runs in the background keeps the session open until it ends.

After a restart, the gateway picks up messages it saved but had not started.
It never starts a message again if work on it may already have begun.
If Telegram stops answering during a send, the answer stays in the session.
The gateway tells you next time you write in that chat or topic that it could
not confirm delivery. It does not send the answer again.

Send `/help` for the commands. A message sent during work redirects it at once,
`/follow TEXT` waits until the work is done and `/stop` ends it. Permission questions have
buttons. A long action arrives as a file, so read it before you allow it.

Send pictures, documents, voice messages, audio or video to give them to the model,
with or without words below them. An album arrives as one message. A file can have
45 MiB, and Telegram itself hands a bot at most 20 MB unless you run your own server.
Models read the same kinds of files as with `psyche run --file`, so none takes video
yet. If a file cannot be loaded or the model cannot read it, the bot says so and
nothing is sent. The session keeps the file, and the copy from Telegram is deleted.

### Voice messages

With the key of a speech service, the gateway writes your voice messages down, shows
you what it heard and gives the words to the model. The recording itself stays in
Telegram. Without a key, or if the service fails, the model gets the recording as
described above.

Answers come as text. `/voice audio` switches a chat or topic to voice messages,
`/voice text` switches back and `/voice` shows the setting, which survives a restart.
`/voice MESSAGE` says only the answer to that message aloud. An answer with code,
tables or links comes as text too, and a very long one only as text. If recording fails
or Telegram refuses the voice message, the text arrives instead. A missing
receipt for a voice message never triggers a second copy as text.

What you say never approves an action. While a question is open, a voice message
leaves it open and waits behind it. Use the buttons.

| Setting | Meaning |
|---|---|
| `PSYCHE_KEY_CORALBRICKS_PAYG` | CoralBricks, paid by use, for both directions |
| `PSYCHE_KEY_SONIOX` or `SONIOX_API_KEY` | Soniox, to write voice messages down |
| `PSYCHE_KEY_ELEVENLABS` or `ELEVENLABS_API_KEY` | ElevenLabs, to say answers. It also needs the ID of a voice in `PSYCHE_ELEVENLABS_VOICE` |
| `PSYCHE_VOICE_LISTEN` | `qwen3-asr-1.7b-value`, `cohere-transcribe-2.0-value` (more accurate), `soniox` or `off`. By default the first one with a key |
| `PSYCHE_VOICE_SPEAK` | `coralbricks`, `elevenlabs` or `off`. By default the first one with a key |
| `PSYCHE_CORALBRICKS_VOICE` | Another voice than `Sohee` |

The recordings and answers go to the service you chose. A wrong setting is reported
at the start and turns off only what it is about.

### Promised reports

If the agent promises to report back at a clear time, the report comes to the
same chat or topic, also when the session has closed or the gateway was restarted
meanwhile. Write `/sethome` in a private chat, a group or a topic to make it the home
chat. Reports that were promised outside Telegram, such as in `psyche chat`, then
come there while the gateway runs. You can answer a report right away: the agent of
that chat knows what it said. If the connection breaks while a report is on its
way, Telegram cannot say whether it arrived. It is not sent twice, and the agent
mentions it in its next answer. See [promises](#corrections-and-contacts).

If the agent promised work, such as checking a build, the gateway opens that chat when
it is due, and the agent does the work there and answers with the result. Work that
was promised in a terminal goes to the home chat once that terminal is closed.

Ctrl+C stops the gateway and the work in progress. `--base-url` selects your own
[Bot API server](https://core.telegram.org/bots/api#using-a-local-bot-api-server).

## Use a reviewed skill

Request a skill when you need it. For example, start in read-only planning
mode and ask for test-driven development on the next turn.

```sh
psyche run --session review --mode plan --skill aim "Clarify the failing case."
psyche run --session review --mode default --skill tdd "Reproduce the failure."
```

In `chat` and the full screen, switch without leaving the conversation:

```text
/plan          only read, search and look things up
/plan off      return to ordinary permissions
/skills        list the skills you can ask for
/skill tdd     give one to the model
/skill tdd Fix the failing test.   the same, with your message
/map           show the folder's design map
/goal          show the open goals of the project
```

Four doors cover most work. Type one alone or with your message:

| Door | Use it to | Changes files |
|---|---|---|
| `/dw why is startup slow?` | find out and explain | no, turns on plan mode |
| `/du add offline mode` | firm up a rough request | no, turns on plan mode |
| `/dg` | finish the agreed work and check it | yes, ends plan mode |
| `/dc the last change` | fact-check a result | no, turns on plan mode |

A door also writes down how far the work reaches, what it must show and when it
stops. That envelope is still there after a restart. Every child the agent
delegates to gets its own piece of it with your request, and one that asks for
more than the door allows does not start. `/dg` adds no question of its own.

Through `/dc` the agent itself only reads. To run tests or try a change, it
hands that to a child, which works in a disposable copy of the folder. The copy
holds your uncommitted changes, but not the files Git ignores, and it goes away
with the session. A command in it can read the original folder and its Git data,
but not write to them. Use `/plan off` to run commands in the folder itself.

End a door with `sw` to add the `swarm` skill or with `vs` to add `arena`:
`/dwsw`, `/dgvs` and so on. The mode stays that of the door.

The old names `fw`, `fu`, `fg` and `fc` open the same doors everywhere. While
nothing runs, they and every name with an ending also work without the slash as
the first word of a message, in any case: `dwsw why is startup slow?`. A bare
`dw`, `du`, `dg` or `dc` needs the slash, because ordinary messages start that
way, such as `du -sh .`. During work such a message goes to that work as it is.

Behind the doors, `/skill devkit` holds an index of playbooks and
`/skill devkit/bug-fix` opens one in full. All of them come with the program, in the
coding pack, and need no other files.

`psyche run` takes the skill names with `--skill`, such as `--skill dw`, and
leaves the mode to `--mode`. It does not open a single playbook such as
`devkit/bug-fix`. Use a conversation for that.

A project can add its own skills to the working folder, each in a folder with
the skill's name. They load only when you name them. One with the name of a
skill of a pack replaces it in that folder, and `/skills` and the reply mark it
`(project)`. `--skill` finds them in the folder you run it in. The model is also
told where the skill's folder is, so a page can name files beside it. A skill of
a project can never end plan mode. Links within the folder work. A link out of
it and a file over 64 KiB are skipped. `/skills` names each skipped folder and
says why.

```text
.agents/skills/deploy/SKILL.md
.agents/skills/deploy/steps.yaml
```

A product can bring skills in the same form, in its
[`methods/skills`](../../crates/contract/README.md#skills-of-the-product), with or
without a pack. Of several skills with one name, the project's wins, then the
product's, then the pack's. This holds for `/skills`, `/skill`, `--skill`, the steps of
a goal and the page that a worker gets. With a `steps.yaml` beside its page, a skill
of the project or the product gives a [goal](#open-a-goal) its steps.

The host records the name, layer, revision hash and body of each requested
skill after the fixed instructions and tools. Only an explicit request loads
a skill. Finish an interrupted turn before adding a
skill or changing mode. Planning persists across restarts and blocks writes,
commands and `edit` children even with `--allow all`. A child that only reads
can still help. Returning to default restores ordinary
permission checks. Skills grant no permissions.

A new `run` selects the product's goal workflow. A new `chat` or `rpc`
selects its conversation workflow. Reopening a session keeps its original
choice and fixed additions, even when the product folder changes.

## Work on several computers

Psyche works on one computer without any setup. To use another one, say a build
server, start the hub on the first and invite the second. The hub's address has
to be on a private network, such as a LAN or Tailscale.

```sh
# On the first computer
psyche fleet serve --listen 192.168.1.10:7433
psyche fleet invite --name builder --label role=build   # prints a token

# On the build server. It asks for the token.
psyche worker join https://192.168.1.10:7433
psyche worker run

# On the first computer again
psyche fleet assign --id build-1 --label role=build -- make all
psyche fleet jobs
```

The worker connects to the hub and opens no port. The connection is encrypted, and
the token tells the worker which hub to trust, so there is no certificate to install. The hub's own computer takes
jobs too, unless you start it with `--no-local`. A program gets the environment of the
worker without the variables that start with `PSYCHE_`, `ICARUS_` or `RIYA_`.

If a computer falls silent for 90 seconds, its job starts again on another
one. Mark a program that acts outside, such as a deploy, with `--outward`. It then
waits until you decide with `retry`, `abandon` or `ended`. `psyche fleet stop` shows
`stopping` until every process of the job is confirmed to be gone. `psyche fleet --help` lists
the other commands, including `rotate` and `revoke`.

The hub keeps its computers and jobs in a file, `hub.db` in the `fleet` folder of the Psyche home. If `PSYCHE_SEAT_POSTGRES` is
[set](#engine-storage), it keeps them in that database instead, also for several hubs at once. The first command with the setting
takes the records of the file along and renames it to `hub.db.moved`. Use the same setting for every `psyche fleet` command.
One without it then stops and says where the records are. Database backups leave them out, so after a restore the hub starts empty
and its computers join again.

A job that waits for a computer you revoked shows `needs_node`. Give it to another one with
`psyche fleet reassign ID --node NODE`, or to any fitting one without `--node`. A job shows
`needs_check` if its computer cannot tell whether the program ended, for example after a crash on a
Mac. `psyche worker unconfirmed` names it there. End what is left and run `psyche worker ended JOB`
there or `psyche fleet ended ID` at the hub. The computer then takes work again.

Conversations and memory stay on the computer where you started them. Agents cannot hand work to other computers yet. The [guide of the shared
package](../../crates/fleet/README.md) explains the rules and their limits.

### Let jobs use your model accounts

A job can call models with the accounts of the hub's computer. The worker needs no sign-in, no
provider key and no second token. List the accounts in
[`PSYCHE_HUB`](../../model-gateway/README.md#lend-accounts-to-worker-computers) before you
start the hub, and name what each job may use:

```sh
# On the first computer, with PSYCHE_HUB set. It also prints the accounts it lends.
psyche fleet serve --listen 192.168.1.10:7433
psyche fleet assign --id fix-1 --node builder --dir /srv/project \
  --model deepseek-flash-latest --account research \
  -- psyche run "Fix the failing test."
```

`psyche` on the worker then finds its gateway, format and model by itself. The first `--model` is
the main one and the second the background model. Without `--model` and `--account` a job gets no
access. `psyche fleet job ID` shows the `model_tokens` of each run. Nothing limits them unless you
add `--budget TOKENS`, which then holds for each run.

The access belongs to one run. It ends with the run, after 168 hours, or as soon as you stop the
job or `revoke` the computer. `rotate` also ends it when the new key arrives: a running job goes
on, but without models. The next job has access again. Answers on their way are cut off within
about a second.

Model calls are answered only on a private address. On a public one, or if `PSYCHE_HUB` is wrong,
the hub says why, gives out jobs as usual and lends nothing. `--no-models` turns lending off.
`psyche hub serve` still works alone or beside the hub, with its own tokens and receipts.

### Let jobs work on a repository

A job can take its code from a [repository of the hub](#repositories-on-this-computer) and bring the result back.
The worker needs no account and no key for it:

```sh
psyche fleet assign --id fix-2 --node builder --repo app -- sh -c '
  git clone "$PSYCHE_GIT_URL" work && cd work && make fix &&
  git commit -am "Fix the table" && git push origin "HEAD:$PSYCHE_GIT_BRANCH"'
psyche git pull open app job/fix-2 "Fix the table"
```

The job sees that one repository and can push one branch, `job/fix-2` here or the one `--branch` names. The access
ends with the run, like the one to models. Create the first repository before you start the hub.
[Large files](#repositories-on-this-computer) arrive and leave as files there too.

### Give files to a job

```sh
psyche fleet assign --file film.mp4 --file notes.pdf -- sh -c 'ffprobe "$PSYCHE_INPUTS/film.mp4"'
```

The job gets the files as they were when you assigned it, to read, in the folder `$PSYCHE_INPUTS`. The hub keeps them in
[its store for large files](#where-attached-files-are-stored) and gives the worker an address for each, good for an hour.
With an S3-compatible bucket the worker fetches from there, so it has to reach that address. A computer fetches a
file once. Later jobs with the same content find it in place, until the 20 GiB for such files are full. Choose
another size with `--cache GIB` at `psyche worker run` or `psyche fleet serve`. `psyche fleet forget` lets go of the
files of a job. If a crash fell between storing files and writing down their job, the next `psyche fleet serve` lets go of files that
no job names, holds again what an open job needs, and names a file that is lost.

## Repositories on this computer

Psyche has a Git server of its own, with issues, pull requests, checks and merges. It needs no GitHub, no other
host and no internet. The first `psyche git` command sets it up:

```sh
psyche git create app                       # or --from FOLDER_OR_URL
psyche git issue open app "Say hello"
psyche git clone app work && cd work
git switch -c hello                         # edit and commit as usual
psyche git push
psyche git pull open app hello "Say hello" --closes 1
psyche git pull check app 2 tests -- make test
psyche git pull merge app 2 COMMIT
```

`pull show` names the COMMIT and says what still blocks the merge. Only that exact commit merges. One that comes
after the checks has to be checked again. `psyche git require app tests` makes a check obligatory, and
`pull check ... -- PROGRAM` runs it on a clean copy of the commit, not in your folder.

Passed checks are enough for a merge. To have somebody look at each commit first, add the name `approval`:
`psyche git require app tests approval`. Then `psyche git pull review app 2 COMMIT --approve` has to come before the merge.
An agent cannot approve what it proposed or pushed itself, and cannot take `approval` back. You can do both.

There are four more repositories from the start: `desk` for files you share with agents, `runs` for what runs
leave behind, `inbox` for what has no place yet and `research` for long documents. Each version of a research
document keeps its number and commit, so a memory can name the exact one it came from.

**What research says is remembered.** While a conversation with the `atropos` engine is open, each new version of a document in a
`research` repository is read in the background with the model that draws memories, and its statements can be recalled
in every project. A memory names its source, such as `git:research/ferry.md/2@COMMIT`, and `psyche git source` prints
that exact text. If an agent wrote that version, the memory says so. Documents are only ever read: correcting a memory changes nothing in Git, nor does `psyche git unlearn`, which
forgets what came from one version or, with `--all`, from the document for good.

**An agent** gets the `forge` tool once there are repositories. It opens issues, makes a working folder, pushes a
branch and takes it through review and merge. In a folder where edits ask nothing, this asks nothing
either. It cannot change the main branch of a program without a pull request.

**Ordinary git** works too. `psyche git pass laptop` prints a password once, and `psyche git serve` answers at
`http://git@127.0.0.1:7435/git/app.git`. Use `--listen` with a private address such as Tailscale's for other
computers, as the connection itself is not encrypted. The hub of `psyche fleet serve` answers at its own encrypted address too.

**Large files stay out of the history.** In a folder from `psyche git clone` you work with a file over 8 MiB as with any
other. Its commits hold three lines that name it, and the content goes to
[the store for large files](#where-attached-files-are-stored) once. A clone from `psyche git serve` with ordinary git
shows the three lines. Use `git lfs track` there, as with any host: the server answers the standard Git LFS client
and keeps its files in the same store. A pull request check and a job of the fleet get the files
themselves. For files of Git LFS, its client has to be installed where they run, as anywhere.

**Another host is optional.** `psyche git link app harbor/app` names a repository on GitHub, and `psyche git sync app`
brings the main branch in step with the sign-in your `git` already has. It only adds commits there. If both sides have
new ones, nothing is sent. Their commits arrive on `outside/main` for a normal pull request here.
For a large file, only its three-line pointer goes to the other host. The content stays in the large-file store.

`publish` syncs the branch and offers the resulting commit. `checks` records how GitHub Actions went on that commit.
If a reply is lost, `publish` looks up the request before trying again. If the request has since been closed,
you get its link. If GitHub still shows no matching request, check both open and closed requests yourself.
Only after confirming that no request was created, repeat `publish` with `--confirmed-absent ID`
using the attempt number in the message.

The repositories are in `PSYCHE_HOME/git`, and their issues in the database, which is the managed one unless
`PSYCHE_SEAT_POSTGRES` names another. Once [backups](#recover-a-postgresql-installation) are set up, they move to `git` in the live data, a link
stays in their place, and every backup holds issues, commits and files of the same moment.

## Work from a design map

A folder with a [design map](../../crates/harness/README.md#design-map) in
`.design-map/` needs no other program:

```text
/map                          card counts, open gates and unfinished cards
/map check                    run every check and list the faults
/map brief berths/waiting     show one card and give it to the model
/map record decision.json     record a decision, as a file or as JSON
/map record --aligned {...}   also mark its cards as settled with their owner
```

`/map record` saves only when the changed map passes every check. When a session
opens, the model learns how many cards there are and which ones still wait for a
decision. In a folder without a map, nothing is added.

## Open a goal

Work that takes several steps or days can keep a ledger. It belongs to the
project, so any later conversation in the same repository goes on with it:

```text
/goal                                   open goals, their cards and what is next
/goal open quay berths/a berths/b       one step for each card of the design map
/goal begin quay berths/a               start a step and tell the agent about it
/goal done quay berths/a --run cargo test -p berths
/goal skip quay berths/a/tidy REASON    leave out a step that may be left out
/goal again quay berths/a               run a step that failed once more
/goal accept quay                       close the goal once all is proved
/goal close quay REASON                 give the goal up. The reason is optional
```

A card that the map does not have is named before anything starts. Each line of
a card needs its own kind of evidence:

| Line ends in | Prove it with |
|---|---|
| `(test)`, `(check)` | `--run COMMAND`, which the agent or a child of the step ran since the step began. It must come last |
| `(file)` | `--file PATH`. For a named output of a step, use `--file NAME=PATH` |
| `(receipt)` | `--receipt ID` |
| nothing | `--seen`, once you looked yourself |

Psyche looks up the run and the file itself, and records nothing while something
is missing. A child belongs to a step when it has the name of the step, such as `sweep`
or `quay:sweep`. Its command counts with the result it really had, and the newest run
decides. What a child only says proves nothing, and neither does a run in a disposable
copy of the folder. Name a file from the folder of the conversation or from the top of
the repository. A run that was cut off proves nothing, even after one that passed. A goal with all its evidence stays open until you accept it. The
state of a card is the one in the map, and `/goal` shows the same.

You can close a goal at any time. `/goal` then lists what was never delivered,
and every conversation that worked on it hears so with its next message. The name of a closed
goal is not used again.

To choose the steps, give a plan as JSON. `method` takes them from a skill that
brings some, such as `tdd`, and `steps` from your own list:

```text
/goal open {"name":"quay","cards":["berths/a"],"method":"tdd"}
/goal open {"name":"letter","goal":"Send the offer","steps":[{"id":"write","task":"Write it","done_when":["It is in offer.md (file)"]}]}
```

A step `id` is one word. `skills` names the skills whose pages come with the
step. The steps of a method bring the page of that method. A project's own skills for a
goal are those at the top of the repository.

A child that the agent delegates to under the name of a running step gets that
step alone, with its skills and the kit that the conversation opened for it. When
two goals run a step of the same name, the child is named `GOAL:STEP`.

With a model that judges, which is the OMP Pass or one you set up for judgments,
`/goal begin` also suggests which role and effort suit a child on the step. The
judge sees the names of the open steps and what each waits for. The line is only
advice: it starts nothing and permits nothing, and the agent may choose
otherwise. Without such a model, or without a clear answer within two seconds,
nothing is added.

A child that the agent starts without naming a role, a model or an effort gets the same look.
The judge then also reads the name and the first 300 characters of the task. The child starts
at once as it was asked, and a note tells you if another role or effort may suit such work better.

## Choose a product

The default is a [coding agent](coding/). `PSYCHE_PRESET=companion` starts the
other [bundled product](preset/) with Moirai, one partner who weighs the
past, decides what matters now and looks ahead. With Clotho selected, ask Moirai
for a tour of the Courtyard to explore the engines. Without it, or with
`PSYCHE_WORLD=off`, no word of the setting reaches the instructions or notes of a new
conversation, nor the screen. The setting and the agent's expression of feelings are independent
options in the opening instructions.

```sh
PSYCHE_PRESET=companion psyche chat --engines pieria,moirai,clotho --session tour "Show me the Courtyard."
PSYCHE_PRESET=companion PSYCHE_WORLD=off psyche run "Read the meeting notes."
PSYCHE_PRODUCT=crates/contract/example PSYCHE_AGENT=mara psyche run "Who are you?"
```

The skills, doors and kits come from the [packs](../../crates/contract/README.md#packs-of-methods)
a product names. The coding agent uses `coding`, and the companion uses `coding` and `general`.
A product of your own gets none until it says so, for example with `packs: [coding]`. A pack
that does not exist stops startup and is named.

Set `PSYCHE_PRODUCT` to a trusted [contract folder](../../crates/contract/README.md).
The binary unpacks the built-in files privately and uses the same folder
reader for both. A malformed product, an incompatible version or a missing
agent stops startup before a session is created. Choose an agent with
`PSYCHE_AGENT` or use the first file ID in sorted order. The selected
agent's model and effort are defaults. Command options and `PSYCHE_MODEL`
take precedence. The contract cannot grant tools or permission.

Use the same selection for listing, resuming, forking and inspecting usage.
External products use their declared name and agent file ID for storage.
Choose different names or session directories for unrelated products.
Both bundled products keep the original local storage IDs, including `core`,
so they share conversations and memories. The village of `psyche world` belongs
to the companion.
A saved conversation keeps its opening instructions and the notes it was given. Start
a fresh one to apply a new voice or setting, or to leave the village behind. `PSYCHE_WORLD=off` also stops the optional
Clotho simulation on resume.

An agent that does several kinds of work lists them under
[`kits`](../../crates/contract/README.md#kits-for-an-agent-that-does-several-things).
The companion has `code` and `research`. It answers ordinary talk directly and
opens a kit with `use_kit` when a task calls for one. The kit's text joins the
end of the conversation, so the instructions and tools stay as they were and the
provider's cache still fits. Every tool works with or without a kit. For large
work the model can pass `kit` to `delegate`, which gives the child the whole
kit. The coding agent has one kind of work and gets none of this. Only
conversations started after the change have it.

### What a `core` declaration does

A product may say in its [`core` block](../../crates/contract/README.md) which engines,
behavior parts, check-ins and spaces it runs. Psyche Core then starts exactly those.

- **Engines.** The declared ones run without `--engines`. If you choose engines yourself
  and leave out one that the product requires, the start stops and names it.
- **Behavior.** The three parts start in any combination. `PSYCHE_GROWTH` still wins for
  the agent's own tastes. `personality` and the initial `preferences` of an agent stand in
  its opening instructions as a starting point.
- **Check-ins.** At its time, each declared check-in becomes one line in the agent's own voice,
  which waits like any other check-in until Lachesis judges whether to say it. It is written only
  when something is open: a goal, a promise that is still to be kept, a question that a real
  room is talking about or ended in dispute, or news that was not told yet. With nothing open the
  agent stays silent and no model is asked. Fiction gives no reason. Times that
  passed while Psyche was closed owe one line, not several. Without `PSYCHE_CONTACTS`
  only the declared check-ins and the agent's own promises are on. With it, your policy applies, quiet hours included.
  A one-shot `run` has none.
- **Spaces.** Each space has its own records, switch and withdrawal policy, and one can stop
  without the others. `PSYCHE_SPACES=harbor=off,attic=on` switches single spaces, and
  `PSYCHE_WORLD=off` all fictional ones. Work, memory and the other spaces go on.
  A space that was once real cannot come back as fiction, or the other way round.
- **The field of a coding agent.** The coding agent has one real `observe` space for its folder
  without any declaration, so it notices what changed there. `PSYCHE_SPACES=field=off` switches
  it off. Daily life in a village still needs `cradle.json` or a product.

### What a declared space does

- **When a space runs.** With `run: when_open`, or without `run`, a space works while a conversation is open.
  One with `run: always_on` also works without one, as long as `psyche space run` runs.
  It takes up a question that you add while it runs, and it runs the village too if that is always on.
  `psyche space run --once` ends when nothing is due, for a timer of your system. Both take the folder
  they watch from `--folder` or from where they start. Two that run at once do no step twice.
- **Limits.** There is none unless the product writes one: `limit: {calls: 20, every_hours: 24}` lets
  that space rest until the window has passed. Nothing else is held back. Questions that go to several
  members at once are one step. It begins only if all of them fit, or if nothing was spent in the window.
  A call that is sent again after an error counts too, but does not stop a step that has begun.
- **Models of single members.** `models: {mara: {model: gpt-6.3-astra, effort: medium}}` gives one
  agent another model in that space. It is found like the model of a [delegated child](#delegation-and-the-sandbox), also on
  another connection. If it cannot be used here, Psyche says so and the model of the space answers.
- **Links.** `links: [{from: watch, to: desk, asks: What does this change for us?}]` turns what one
  space comes to into a question for another. Only the originals go along as evidence. Each cause
  passes a link once, also after a restart, and links work with the memory switched off. What
  comes late in a conversation may be taken up in the next one.

What a space does follows from its `protocol`. `observe` notices which files in the folder of
the conversation changed, by name, size and time, without opening one or asking a model.
If the folder or a part of it cannot be read, the space records `unknown` with the time of the last
good look. The parts that can be read are still followed.
It needs an agent with the `read` tool. A real one also [reads what changed](#a-space-that-watches-your-documents).
The other protocols take questions from
`$PSYCHE_HOME/spaces/<id>.json`, a list in the format of
[the advisory room](#asking-the-advisory-room) with an optional `at` in Unix milliseconds.
Evidence can name pictures and other files that lie in the same folder, as in `"files": ["plan.png"]`.
A model that cannot see them is told so, and a file that is missing holds back only its own question.
A fictional space with the protocol `turns` runs daily life instead if that file holds an object in the
format of `cradle.json`. So several lives can go on beside each other.
The product's agents are the members, so it needs two or more, and they speak with their voice
from Lachesis. The ID `village` stands for the village of `cradle.json`.
Its events stay when a source is withdrawn, so a village with `withdrawal: remove_derived` does
not start. A long absence there closes as one gap, whatever its `missed_time` says.

```sh
psyche space harbor
psyche space forget harbor server-move-1a2b3c4d
psyche space stop harbor server-move-1a2b3c4d
psyche space stop harbor
psyche space start harbor
psyche space forget harbor
```

The first command prints what the space recorded, one JSON line each. The second withdraws one
question with everything made from it. `stop` ends a question for good but keeps its records, and
nothing of it is current any more, even if an answer was on its way. Without a question the
whole space rests until `start`, also where it is running now. `forget` without a question is
final: the space goes with its questions and what it took from documents, and its ID stays taken.
A room's result is a proposal and changes nothing.

What a real room comes to is news for the person. It waits in the same queue as
[news from watched documents](#a-space-that-watches-your-documents), and the agent says it in the
open conversation when Lachesis finds that it fits, or in the next one. The line names the command
that prints all of it. A hypothetical room is for questions such as "what if we drop this table?".
Its news begins with "Only supposed, not real", and nothing of it is remembered as a fact or
changes how agents feel about each other. A fictional room tells nothing.

With `protocol: turns` and three or more agents, they talk one at a time. An agent who is called
by name answers next. Otherwise the [judge](#model-settings) says who has something to add, and whoever
waited longer than a full round goes first. Each sees only their own evidence and what was said aloud.

### A space that watches your documents

A product that declares a space with `reality: real` and `protocol: observe` has an agent that
follows the documents in the folder of the conversation. The coding agent does too, but it
brings up no news by itself. News is for declared spaces only.

- **What it reads.** Files ending in `md`, `markdown`, `txt`, `rst`, `adoc`, `org`, `tex`, `csv`,
  `tsv` or `html`, the first 64 KB of each and 1,000 files at most. What lay there before is the
  starting point and no news. A deleted file is not reported. Your exclusions apply. Text in
  UTF-8, UTF-16 and the Korean encodings CP949 and EUC-KR is read. Any other encoding is
  named once in a notice.
  Another layout of the same words, such as line breaks, list marks or column widths, is no
  change. Folders that tools fill, such as `dist`, `build`, `coverage` and `target`, are left out.
- **The first look.** With an OMP Pass or a [dedicated judge](#model-settings), a fast judge
  first compares a document with the version that was read last. If it is sure that
  the document says nothing else, as with a typo or a time stamp, the change ends there. Without a judge or
  a clear answer the document is read. A new copy of a document that is already known is not read twice.
- **The quick look.** The [background model](#model-settings) reads what is left
  and notes what it is about. While nothing changes, no model is called.
- **Never in your way.** A turn of yours stops the model calls of every space at once. Afterwards
  they begin again at the step where they were, what you asked for first and daily life in fiction last.
- **The long look.** A question that needs more thinking goes to CoralBricks as a delayed batch, which
  answers within hours for less. `PSYCHE_RESEARCH_MODEL` chooses its
  model or `off`. Without a CoralBricks key there is none. Nothing waits for it.
- **Memory.** Sentences that stand word for word in the document join the memory of this project,
  with the document as their source. After a change the new words answer, and the old ones stay
  as what was true until then.
- **News.** Lachesis decides whether you hear of a change now, later with other news or only when
  you ask. Say when you want it, as in "summarize it for me every 30 minutes" or "no more of these",
  and how you take the news teaches it too. Without `PSYCHE_CONTACTS` it speaks up eight times a day at most,
  not counting times that you named. `PSYCHE_CONTACTS=off` ends all of it. If no judge answers,
  news waits for a time that you named or until you ask.

```sh
psyche space forget watch notes/plan.md
```

This withdraws the document itself by its address, and with it what the space kept, the memories and
the news. The file stays where it is and is not read again. `/forget` in a conversation is for messages.

## External tool servers

List servers that speak the Model Context Protocol in `mcp.json` in `PSYCHE_HOME`,
or name another file with `PSYCHE_MCP_SERVERS`:

```json
{"servers": {
  "github": {"url": "https://api.githubcopilot.com/mcp/", "token_env": "GITHUB_TOKEN", "about": "Issues and pull requests"},
  "browser": {"command": "npx", "args": ["-y", "@playwright/mcp"], "about": "A web browser"}
}}
```

The fields are those of a [contract](../../crates/contract/README.md#external-tool-servers).
A server here replaces one of the same name in the product. A program runs with
your account's rights and outside the shell sandbox, so list only ones you trust.

The model finds these tools with `find_tools`, which starts or contacts the
servers, and uses them through `call_tool`. Both run without a question. With
`PSYCHE_APPROVALS=every` Psyche asks before each call, unless you allow a
tool ahead with `--allow github__get_issue`. If a server is missing, the
conversation goes on without it. Tools that change nothing can be listed, as in
`"read_only": ["get_issue"]`. They then also run in plan mode. What a server says about its own tools is not taken for this. Child sessions
and the T3 bridge do not call these tools. A saved conversation keeps the tools it opened with, so start a
fresh one after adding the first server.

## First conversation with the live runtime

Use the Rust toolchain pinned by the repository. Supply `ICARUS_BASE_URL`
and `ICARUS_API_KEY` through the environment of the process. Keep both
out of arguments, project files and session logs. With the built-in gateway,
`psyche key set ACCOUNT` keeps the key in the
[system keychain](../../model-gateway/README.md#the-system-keychain) instead.
Psyche does not mask conversation text. A key that appears in a message, a
file the agent reads or command output reaches the model and the journal.

### Engine storage

PostgreSQL keeps the conversations, the engine records and the search index of a
folder in one database. Nothing has to be set: Psyche creates and runs its own
server, with its data in `PSYCHE_HOME/postgres`. Its programs come with the
[release archive](../../scripts/release/README.md). For a `psyche` that was built
or installed alone, unpack the
[server archive](../../crates/storage/postgres/server/README.md) as a folder
named `postgres` next to it, or set `PSYCHE_POSTGRES_PROGRAMS` to the unpacked
folder. Without either, Psyche uses the programs of an installed PostgreSQL 18 if
it has [pgvector](https://github.com/pgvector/pgvector), which memory needs: on a Mac
that of Homebrew (`brew install postgresql@18 pgvector`), on Linux
`/usr/lib/postgresql/18` (packages `postgresql-18` and `postgresql-18-pgvector`). It
only takes the programs. The server, its data and its socket are Psyche's own, apart
from any database that already runs. An empty `PSYCHE_POSTGRES_PROGRAMS` switches
this search off. A PostgreSQL that happens to be on `PATH` is never used.

These settings in the process environment change the choice:

| Setting | Storage |
| --- | --- |
| None | The server that Psyche runs. Files as long as its programs are missing |
| `PSYCHE_SEAT_POSTGRES=managed` | The server that Psyche runs, and nothing else |
| `PSYCHE_SEAT_POSTGRES=ADDRESS` | A local PostgreSQL server that a person runs. Psyche never starts or stops it |
| `PSYCHE_SEAT_STORAGE=file` | The light mode without a database: conversations are JSON Lines files and engine records one file |

A named database never replaces another one when it fails. The last two rows
contradict each other, so Psyche refuses to start with both.

#### A folder that began in files

The first conversation with a database moves the folder there. It keeps every
number, so memories, rules, promises and finished work stay linked to each other
and to the conversations. Nothing has to be repeated, and nothing is deleted:

1. The engine records are copied in one transaction, read back and compared
   with the file. A difference takes all of it back.
2. Only then does `engines.postgres` bind the folder to the database, and
   `engines.json` becomes `engines.json.imported`.
3. Each conversation moves in a transaction of its own and its file gets the
   ending `.imported`. The clocks and the delivery ledgers of promised reports
   follow, for everyone in the folder, with the same ending. A backup waits for them.

A stop in between loses nothing and repeats nothing. Before the second step the
files still count, and the next start begins again with the same place in the
database. After it the database counts, and the next start moves what is left.

Without a setting, a folder that has not moved yet also opens if the database
cannot start, another session still uses its files or a record does not fit. Psyche
then says why, stays in the files and tries again at the next start. With
`PSYCHE_SEAT_POSTGRES` it stops instead.

A conversation starts the managed database if needed, and the last one to
close stops it. To keep it running, use these commands:

| Command | Result |
| --- | --- |
| `psyche start` | Prints `database ready`, applies this version's migrations and prints `core ready` |
| `psyche status` | Prints whether the database is ready. Exits 1 if it is stopped. Without a database it says that everything stays in files and how to add one |
| `psyche stop` | Writes everything to disk and stops. Refuses while a conversation is open |
| `psyche migrate` | Applies this version's migrations in one transaction, then those of the product in `PSYCHE_PRODUCT` in another |

Once a folder is in PostgreSQL it never goes back to files. If its server is
unreachable, Psyche refuses to start the conversation before creating a session.
A folder in a server of your own needs `PSYCHE_SEAT_POSTGRES` on every
conversation open, even with all engines disabled.

An invalid setting stops startup without printing its value. If the server goes away during a
conversation, operations that need it report an engine storage error.
Psyche stops before sending a request whose sources it cannot check.

Psyche does not mask the setting or its password if they appear in a message
or tool result. Local socket authentication without a password avoids that.

Attached files always stay in the sessions folder. Jobs of a T3 worker keep
their journals as files in its own state folder.

Keep `engines.postgres` with the sessions folder when moving or restoring
it. A copied folder shares the same memory. Use only one copy.

#### Collecting for training

With PostgreSQL, Psyche also collects what the agent and its engines did and how you
took it, in the schema `psyche_corpus` of the same database. It is there to train a model
later. It sends no extra model request, an answer never waits for it, and no running
agent reads it. Your words stay in the journal and the collection points to them. Only
the prompts of background judgments and the questions and candidates of memory search are
copied, because no journal has them. Once you delete the message that such a copy was made
from, no export takes the copy.

- `PSYCHE_CORPUS=off` stops it. What was collected stays.
- `psyche feedback good` or `psyche feedback bad too long` rates the last answer, with
  `--session ID` for another conversation. A later rating replaces the earlier one. A
  product loaded through `PSYCHE_PRODUCT` allows it with
  [`feedback`](../../crates/contract/README.md#learn-what-people-think).
- `psyche corpus export sft DIR` writes files for training and notes their checksums.
  `atif`, `dpo` and `reranker` are the other formats. Answers of providers that let no other
  model learn from them [stay out](../../crates/corpus/README.md#files-for-training), and so
  does what you deleted.
- `psyche corpus replay` lets the local reranking model order again what recall ordered
  earlier. It needs `psyche models fetch`, asks nobody outside and changes no memory.
- `psyche corpus forget SESSION` or `--all` deletes what was collected. A conversation that
  still exists is collected again, so delete it first or turn the collection off.
- `psyche doctor` says so if the collection takes nothing or falls behind. The next
  conversation brings it up to date.
- With the file seat nothing is collected.

The collection uses the login of the database, which owns its tables. What keeps an agent
out is that Psyche has no code path that reads it. To separate the login as well, see
[the package](../../crates/corpus-pg/README.md#write).

### Model settings

A worker computer without keys can use the accounts of another one. Run
`psyche hub serve` there and set `PSYCHE_GATEWAY=hub` here. See
[Lend accounts to worker computers](../../model-gateway/README.md#lend-accounts-to-worker-computers).

To use a Claude subscription in place of a gateway address and key, set
`PSYCHE_GATEWAY=claude-subscription`. See
[Use a subscription](../../model-gateway/README.md#use-a-subscription).
Background work then defaults to the model `haiku`. For a ChatGPT subscription
set `chatgpt-subscription`, or `codex-subscription` to go through the official
`codex` client. Background work then defaults to `gpt-6-luna`. For Grok use
`grok-subscription`, whose background default is `grok-4.5`. For Google's official
Antigravity client use `antigravity-subscription`, whose background default is
`gemini-4-hydrogen`.

`PSYCHE_HOME` defaults to `$HOME/.psyche`. Set `PSYCHE_MODEL` to
the model name supplied by your gateway. `PSYCHE_FORMAT` selects
`anthropic-messages` for Opus or `openai-responses` for Astra.
Psyche shortens a long conversation before it reaches the model's context
size. It knows the size for the exact names of current Claude, GPT-6, DeepSeek
Flash, Grok and Gemini 4 models, with or without a gateway's provider prefix. GPT-6
models count as 272,000 tokens, since longer requests cost more. A Claude
subscription has the same sizes as the API, and a name that ends in `[1m]` counts as
1,000,000. Set `PSYCHE_CONTEXT_WINDOW` to the total
size in tokens for any other model or to replace a known size. Without either,
Psyche shortens only after the provider rejects a request for length.
Lasting memories and the character's day are chosen again at each cut and kept
word for word beside the summary, within a fixed size.
With a known size, a long conversation also lowers the output limit when the
remaining window cannot hold it. See [Output limit](#output-limit).

Memory adds at most 6,000 characters to a message, and far less to small talk. Set
`PSYCHE_RECALL_CHARS` to another number, up to 32,000. A conversation gets each
memory once, and again after it was shortened. What a tool printed in an earlier
conversation is not repeated, only what was said and learned there.

A background model extracts memories from conversations. It reads the short turns
of an open one together, once it has been quiet for five minutes or they add up to about 16K
tokens. `--wait-engines` does not wait for that. Set
`PSYCHE_EXTRACT_SOURCE_FILTER` to choose what that model reads. The default is
`without_lookups`. It leaves out searches, listings and files that the agent
merely read, shows one line for any other tool, and keeps what you said. `all` reads those
too. `person_and_actions` shortens the agent's own replies to about 40 tokens
and keeps everything else that `without_lookups` keeps. `person_only` reads only your messages. `none` turns
extraction off. The conversation stays searchable and `remember` works with
every value. `person_and_actions`, `person_only` and `none` are for comparison.
Their effect on answers has not been measured. The setting does not apply with
`PSYCHE_MIND=off`.

The core sends chat and delegated turns to the session model. Set
`PSYCHE_BACKGROUND_MODEL` to a lightweight model on the same gateway and
account for memory, world activity, periodic checks and summaries. The
default is `deepseek-flash-latest`, or the small model of the subscription that
serves the conversation. With a [CoralBricks](#coralbricks) key, its Value tier
comes first. An unavailable route never switches to the chat model. The report
about it names the model and the setting. `psyche doctor` asks each gateway for its list of
models, without calling one, and warns about a background or decision route that is
missing there, does not answer or refuses the key. With Rhea, both profiles must support Chat Completions.
To give one kind of work its own model or provider, see
[Settings for each kind of call](#settings-for-each-kind-of-call).

Psyche puts no limit on the calls, tokens or money of background work. A
provider's own limit is reported as it is. Only a kind of work that keeps failing
rests: after the first failure and two more in a row it is left alone for 15
minutes, and then one send finds out whether it works again. The conversation
and the judgments never rest. `PSYCHE_BACKGROUND_RETRIES` changes the number of
further failures. It takes a nonnegative integer.

One judgment and one other background send can run at the same time. The core
counts what each kind of work used since the process began, also for failed and
cancelled sends. Missing counts stay marked incomplete, and an unknown charge
stays unknown. What lasts are the receipts, one for every send, which hold no
prompts or answers. The host can read the count with `Bridge::usage` and bind a
dedicated probability provider with `Bridge::judgments`. Earlier versions kept
`budget-*.ledger` files in the sessions directory. Nothing reads them any more, and
they can be deleted.

#### Output limit

One chat answer may use up to 32768 output tokens, thinking included. Choose
another limit for a new session with an option or a variable:

```sh
psyche run --max-output 64000 "Write the full report."
export PSYCHE_MAX_OUTPUT=16000
```

`--max-output` comes first, then `max_output_tokens` for `chat` in
`PSYCHE_CALL_KINDS`, then `PSYCHE_MAX_OUTPUT`. Choose a smaller limit if the
provider refuses the default for your model. Psyche does not know each
model's own ceiling. The direct ChatGPT subscription accepts no limit.

With a known context size, Psyche halves the limit until it fits
beside the conversation, with 4096 tokens to spare. It keeps at least 4096
tokens beyond a thinking budget. With less room than that it sends the
original limit, and a length refusal shortens the conversation.

#### Settings for each kind of call

`PSYCHE_CALL_KINDS` holds a JSON object with one entry for each kind of model
call you want to change:

| Kind | Work | Thinking | Output tokens |
| --- | --- | --- | --- |
| `chat` | Conversation and delegated turns | the selected agent's effort | 32768 |
| `summary` | Shortening a long conversation | `low` | the session's limit |
| `extract` | Drawing memories | `off` | 32768 |
| `organize` | Comparing and reflecting on memories | `low` | 32768 |
| `dreamer` | Observations about people | `high` | 32768 |
| `reaction` | Choosing a public phrase | `high` | 32768 |
| `world` | Clotho simulation | `low` | 32768 |
| `world_meeting` | Held meetings in Clotho | as `world` | as `world` |

While thinking is unset, extraction uses `low` where a model is known to have no
off: `gpt-6.2-sol` on a ChatGPT subscription, newer Claude models, and the official
Antigravity and Grok clients, which take only thinking levels. A value that you set
goes out as it is, also an `off` there. Choose `default` to leave the effort to the
provider. If a provider or client refuses a value, that call fails and says so.

An extra `background` entry applies to every kind except `chat`. Each empty
field takes the value from `background`, then the default above. Without the
setting, requests stay as they were. Typed judgments keep their own route.
Without a dedicated judge the background model answers them, with
`background.thinking` or else `low`, within `background.max_output_tokens` or
else the session's limit. They use the slot
for judgments. They wait for
another judgment to finish, and retry a passing failure twice, for at most a
minute in total. `cache --jsonl` lists each of their sends.

```sh
export PSYCHE_KEY_FAST="..."
export PSYCHE_CALL_KINDS='{
  "background": {"thinking": "low"},
  "extract": {
    "model": "fast-model",
    "thinking": "off",
    "max_output_tokens": 8000,
    "endpoint": {
      "url": "https://provider.example/v1",
      "wire_format": "openai-chat",
      "api_key_env": "PSYCHE_KEY_FAST"
    }
  },
  "dreamer": {"thinking": "high"}
}'
```

- `model` overrides `PSYCHE_BACKGROUND_MODEL`. For `chat` it overrides
  `PSYCHE_MODEL`, and `--model` overrides both.
- `thinking` is `default`, `off`, `minimal`, `low`, `medium`, `high`, `xhigh`,
  `max`, another level of the provider or `{"budget_tokens": N}`. `default` sends
  no setting. A provider may support only some of the levels. Psyche sends your choice and reports a refusal.
- `max_output_tokens` includes thinking. For `chat` it overrides
  `PSYCHE_MAX_OUTPUT`, and `--max-output` overrides both.
- `world_meeting` takes each empty field from `world` first. Give it a stronger
  `model` to have the turns and accounts of held meetings written by that one,
  while days, nights and passing exchanges stay with `world`. Both are
  counted as background work.
- `attempt_seconds` and `total_seconds` apply only to `world` and
  `world_meeting`, from 1 to 3600.
  The first limits one send, the second a request with all its retries. Unset,
  they are 150 and 360 with `off` or `low` thinking, and 360 and 600 otherwise.
  A step that fails after an answer began waits for about the sum of its
  requests before the next try, so long totals also slow recovery.
- `endpoint` is inherited as a whole, so a key only goes to its own URL.
  `wire_format` is `anthropic-messages`, `openai-responses` or `openai-chat`.
  `api_key_env` names a variable that starts with `PSYCHE_KEY_`. Never put the
  key itself in the table. For `openai-chat` the variable can also hold an
  absolute `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference, and an optional
  `account` labels the key in receipts. Shell tools never receive this table or the named keys.
  `{"subscription": "claude"}` alone sends this kind to that subscription. Use
  `chatgpt` or `codex` for a ChatGPT one, `grok` or `grok-direct` for Grok, and `antigravity` for Antigravity.

| Thinking | `anthropic-messages` | `openai-responses` | `openai-chat` |
| --- | --- | --- | --- |
| `off` | `thinking.type: disabled` | `reasoning.effort: none` | `thinking.type: disabled`, or `reasoning_effort: none` for Google and CoralBricks |
| level | `output_config.effort` | `reasoning.effort` | `reasoning_effort` |
| budget | `thinking.budget_tokens` | no field | `reasoning.max_tokens` |

Psyche stops before opening a session if the table names an unknown kind or level or
an incomplete endpoint. It does not judge whether a model takes a setting. A call
with a token budget fails where nothing can carry one: on `openai-responses`, on
Google and CoralBricks, and through the `codex`, `grok` and `agy` clients. The
`claude` client would silently change a budget below 1024 or not below the output
limit, so that call fails too. `ICARUS_BASE_URL` and `ICARUS_API_KEY` stay required
unless `PSYCHE_GATEWAY` selects a subscription. `RIYA` can take the key from the
keychain instead. If
`chat` has its own endpoint, set `PSYCHE_FORMAT` for `ICARUS_BASE_URL` or give
`background` an endpoint.

A new session records its chat model, thinking and output limit, so later
changes to those apply only to new sessions. A saved session needs a chat
endpoint with the same wire format. Every kind counts toward the background
limits above, and a failed call never moves to another provider. The one exception
is background work on [CoralBricks](#coralbricks), if nobody chose its model.

To enable typed judgments in the CLI, set `PSYCHE_JUDGMENT_URL` and
`PSYCHE_JUDGMENT_MODEL` as described in
[Dedicated judgments](../../crates/model/README.md#dedicated-judgments).
Without them and an [OMP Pass](#omp-pass), nothing is sent. An invalid
setting stops the start. With the route set:

- With the default Mind engine, Atropos asks four questions about each recalled
  passage and reorders them. A passage that the judge is sure has nothing to do with the
  question is left out, so a question that no memory fits gets none. Doubt keeps it.
- Once an answer is out, it reads the answer beside the tool calls of that turn. A note says so
  if it is sure that the answer claims an action that no call shows, ends by announcing work that
  nobody is doing, or breaks a [rule](#corrections-and-contacts) that you approved. Corrections that you have not
  approved are never compared. No turn waits for it, it takes at most five seconds, and the answer
  stays as it is. Plain wordings in English and Korean are noticed without a judge.
- While an answer is being written, it reads your message and weighs how much thought it needs. If
  another effort clearly suits it better, a note after the answer names the `/effort` command, once
  for each change. The full screen shows `try /effort LEVEL` in its status line instead. Psyche never
  changes the effort itself.
- A `find` that describes a file gets its eight likeliest files checked against a part of their
  text, and a look of the [browser](#accounts-screens-a-browser-and-the-desktop) can name the element it seeks.
- Lachesis asks it before a check-in or draft and about a repeated correction, as
  described below. A direct question goes straight to the writing model.
- Judgment calls share the token, cost and call limits above, but not the
  retry limit. A deferred, late or uncertain answer leaves the turn
  unchanged, and a failed call skips the rest of its batch. Three failed
  calls in a row are reported once on stderr. The conversation continues
  without judgments, and they return when the server answers again.

#### Corrections and contacts

These features need the `lachesis` engine. Corrections are on by default. Contacts and
open decisions are off. Their limits have no recommended values yet, because no live
comparison has measured them. If a
switch is set and the engine is not selected, Psyche says so on stderr and in the
answer to each request.

Psyche keeps the person's corrections. `PSYCHE_ADAPTATION=N` sets the number of
separate cases, at least 2, that must share a correction before Psyche proposes it
as a rule. It is 2 unless set, and `off` turns corrections off. A first correction applies only to its own case, and
only the person can approve a rule. In chat:

```text
/case invoices march sam
/correct 17 method Put commas in every total.
/rules
/rule 1f0c2a9b approve
/rule 1f0c2a9b withdraw
```

A lasting correction in the conversation itself, such as "From now on, put
commas in every total" or "앞으로 존댓말로 답해줘", is kept without a command. It
needs both a word that makes it last and a direct request. It holds for every
later conversation with the same task and recipient until the person withdraws
it, and `/rules` lists it as `lasting`. Questions and quotations are ignored. A
request for one time only, such as "Just this once, answer in French",
"Summarize this PR" or "이번만 표로 정리해줘", is never kept.

After each turn the judge described below also reads what your message meant, so
any wording counts. "또 표 썼네" is kept as a first correction in its own case.
"이제 표 써도 돼" ends a rule, and a yes in your own words approves one that the agent
asked about. What replaces a lasting rule lasts as well. This is one short
background call for each message, and the answer never waits for it. Where no
judge answers, only the plain wordings above count. When you correct a memory,
a rule from the same words ends with it.

The same correction in slightly different words counts as one rule, for example
"Don't use emoji" and "Please do not use emoji". After a turn, the judge described
below also compares corrections that look alike and joins those that ask for the
same thing. `/rules` shows the latest wording.

Psyche repeats every correction that applies beside each new message, also after
reopening, until it is changed or withdrawn. A child gets those about the work with
its task, and none about how the agent speaks. If two disagree, the later one wins.
The wording stays the same from message to message, and the fixed instructions
never change. While corrections are on, openings from Atropos leave out the requests
that Psyche keeps this way, so none reaches the model twice there, and one that you
withdraw does not come back. Atropos still keeps the original words, and a question
about them can recall them. A standing request made while corrections were off, or
one that Psyche did not recognize as lasting, stays in Atropos's openings.
Once a correction is proposed as a rule, the judge also checks whether it fits
other cases and agrees with the other corrections. `/rules` shows the result. It
approves nothing. All of this happens after a turn, and no message waits for it.

An agent with [`kits`](#choose-a-product) can also take a message for the wrong kind
of work. Suppose you answer "Treat this as writing, not coding" after it opened its
code kit. The judge notices that after the turn. Later messages in the same case then
carry a short hint about the mix-up, also after reopening. Only the two latest hints
are shown. One leaves when you forget either message. A hint is no rule, so `/rules`
does not list it.

How far a rule reaches depends on what it is about. One about tone or address
belongs to that agent, in every project. One about work belongs to the project, and
all its agents share it. If it is unclear, it stays with that agent in that project.
A project is a repository with all its worktrees, or else the folder.

If you state the same taste in three separate messages, the agent asks once whether to
make it a rule. Your "yes" does so, and it is not asked again. An approved rule
is a record of its own with its text, scope and version, so it stays when you forget
the conversation it came from. Withdraw it to end it. A clear new request replaces an
older one at once. If two could both be meant, the agent asks once.

Take the number from `/history`. The kind is `method`, `tone`, `greeting`, `personal`,
`promise` or `ambiguous`. Only a method can reach another recipient, after a
separate approval. Delegated workers never receive corrections or the agent's
name, voice and specialty.

##### When agents speak first

Promised reports are on without a setting. Agents never speak first unless
`PSYCHE_CONTACTS` allows check-ins or temporary drafts. `PSYCHE_CONTACTS=off` turns
promises off too. Otherwise pass a JSON object:

```sh
export PSYCHE_CONTACTS='{"cap":1,"window_ms":86400000,"first_gap_ms":3600000,
  "quiet":["22:00","08:00"],"check_ins":true,"proactivity":"conservative",
  "draft_bytes":20000}'
```

- `cap` limits check-ins and drafts from all agents within `window_ms`.
- `first_gap_ms` is the first wait after a contact without a reply. It doubles
  each time until the person replies.
- `quiet` holds check-ins and drafts between two local times. Promised
  reports still arrive. Set `utc_offset_min` if the
  host cannot tell the local time. If neither is known, every hour is quiet.
- `check_ins` is `false` unless set. Turning it off also holds check-ins that
  already wait.
- `draft_bytes` limits what one draft may read and produce. Without it, no file
  is opened. The agent also needs the `read` tool.
- `decision` is `judge` unless set. Before each check-in or draft, Psyche asks
  whether it fits now and presents it only if the answer is to speak. The question
  holds the last twelve messages of the session, the local time and the time since
  the person last wrote, and what the host says they are doing. The agent stays
  silent if they asked for quiet, turned such help down, are in a meeting,
  concentrating or asleep, or if the message is small talk, repeated, unrelated or
  only comments on what they are doing. The dedicated judgment route answers it or,
  without one, the background model. If nobody answers
  or the answer is uncertain, nothing is said. Use `host` only if your own scheduler
  has already decided. The person's preference, quiet hours and limits apply either
  way.
- `proactivity` says what else is a reason to speak first. It is `conservative`
  unless set.
  - `conservative`: the person asked for the message, a promise or a deadline is
    due or at risk, or they are about to make a mistake that it prevents.
  - `balanced`: also if they ask for help, are stuck, or have an unfinished task and
    are looking for the very thing that the message offers. Releases before this
    setting used this level.
  - `proactive`: also a specific and useful offer for the current work at a natural
    pause.

A request such as "Stop checking in" or "연락하지 말아줘" stops check-ins, and
"Don't bother me" or "방해하지 마" asks for quiet. Fixed rules in English and Korean
recognize both before the message goes anywhere, without a model. Both last until
`/contacts open`. Every check-in that will not be sent is reported with its reason.

If the agent itself promises something for a clear time, as in "I'll report back at
3 pm", the report is booked once without a question. "Don't remind me" or "알려주지
마" cancels it. A promise without a clear time books nothing, and neither does
a one-shot `run`. Reports ignore quiet hours, limits and every `/contacts` setting. To
mute them, use your device or messenger. Psyche says when it has booked one and where it will arrive: in the
chat of a messenger where it was promised, in the [home chat](#work-from-telegram),
or in an open conversation. If none is open, the next one shows it.

A reminder is only passed on. If the agent promised to do something, as in "I'll check
the build and report back in 20 minutes", it does that when it is due: a turn starts in
the conversation where it was promised, with the permissions of that conversation. If
that terminal is closed, the turn starts in the home chat while the gateway runs, or
else in the next conversation you open. It starts once. If Psyche stops in the middle
and nobody can tell how far the work came, it says so and does not repeat it.

A promised report that is still open also stands beside each new message, so the
agent keeps to it. Beside a message, corrections come first, then open promises,
then what the engines recall. If `PSYCHE_CONTEXT_WINDOW` leaves too little room,
only the last of the recalled notes are left out.

Check-ins are delivered while a `chat` or `rpc` session is open. In chat, use
`/contacts` to read the state and `/contacts stopped` to end check-ins. See the
[protocol](PROTOCOL.md#contacts) for host requests.

#### Mood, closeness and the agent's own tastes

Lachesis can keep two more parts of an agent. A product that declares `feelings` turns
both on, and the coding preset does not. `PSYCHE_GROWTH=on` or `off` changes the second
one alone.

- Mood and closeness, with how the agent addresses you. They come from what happened
  between you, fade with time and shape only how the agent speaks. No screen shows
  a number. Work requests, delegated workers and promises never receive them.
- The agent's own preferences and what it learned about itself. The product's persona is
  where it starts, and it may grow from there.

As you grow closer, the tone softens first. `PSYCHE_TEMPER` decides about casual speech
and nicknames: `checks`, the default, asks you first, and `easygoing` lets the agent
switch by itself. "Call me Jo" or "존댓말로 해줘" applies from the next answer either way.

With either part on, the model also has a `persona` tool. With it the agent can look at
these parts, change or clear them and let one recalled memory go. Forgetting a message
does not roll back mood or closeness.

#### Open decisions

`PSYCHE_DECISIONS=on` keeps decisions the person has left open in this folder.
`/undecided 17 Which bank to use` marks one from message 17 and `/undecided` lists
them. After 90 days, opening a `chat` or `rpc` session asks about the one that has
waited longest, and then not again for 14 days. The pause starts only once the
question was written out. Answer with `/decide ID confirm`, `keep_deferred` or
`discard`. Forgetting the message erases its decision. A person who has asked for
quiet is not asked.

An open decision lapses after 365 days. `/decide ID pin` keeps it open until it is
settled. `psyche doctor` warns about those of the current folder that have been open
for 183 days or more, and counts the ones in other folders. It changes nothing, and
a warning still exits 0.

Start a named session.

```sh
psyche chat --session first
```

Type a question. While the agent works, use `/interrupt TEXT` to cancel
the current model call or running tools and give new instructions. The
agent waits for tool exit before continuing. An interrupted command may
already have changed files or sent data. Use `/follow TEXT` to queue a
follow-up without interrupting the work. Inspect the
exact arguments before entering the displayed `/yes` or `/no` command.
With one open question, `/yes` or `/no` alone answers it. With several,
include the displayed run, act, revision and permission ID.
An approval belongs to one run, act and revision. `/stop` requests a stop.
Wait for confirmation. When idle, `/model NAME` and `/effort LEVEL` change the next
answers, `/compact` has the model summarize the conversation before the next one,
and `/exit` leaves. During work, `/exit` leaves once that work ends. `/help` lists the commands. The [full screen](../../terminal/README.md#commands) has more
commands and a menu for them.

```sh
psyche sessions
psyche resume first
psyche run --session first "Summarize the last answer."
psyche cache --session first --jsonl
```

`psyche sessions` shows the name of each conversation, or its first line in quotes,
with the local times of its start and last entry and its folder. With `--jsonl` the
times are Unix milliseconds.

### What runs without a question

An agent works without asking, in the terminal and through T3, whether it is the
coding agent, the companion or one of a product. It reads, edits, runs commands, builds
and tests, looks things up, pushes and deploys, also outside the current folder,
and hands tasks to children. When you ask, it also saves or corrects a memory in
your own words. Psyche asks once, about that exact call, before a command that
wipes the whole computer, your whole home folder or a raw disk, such as
`rm -rf /`, `rm -rf ~` or `dd of=/dev/sda`.

A local test or build that was cut off may run again without a question. When
the outcome of a push or another outside act is unknown, Psyche asks first.

A refusal blocks the call. An approval covers one start of it. `run` has nobody
to ask, so it refuses such a call unless `--allow` names its tool.

Commands run as your account in an ordinary shell. This check prevents
accidents. It does not see what a script does or contain hostile code.
For code you do not trust, use the setting below or a container.

`PSYCHE_APPROVALS=every` asks before every write, command and delegation and
runs commands in the sandbox described next. It applies to every agent and to T3.
`PSYCHE_APPROVALS=workspace` is the default and selects the rule above.

A child cannot ask, so a call that needs an answer fails there and the parent
has to make it.

### The work list

For a request with several separate steps, the model can keep a list with
`work_list`. It needs no approval and changes no file. If the model gives a
final answer while parts of that list are open, Psyche sends it back to the
work, at most twice for one message. A question to you, a refusal, a stop and
plan mode always let the answer stand, and so does anything you say after the
list was written. Parts that are still open also stay beside the summary of a
shortened conversation. Without a list, as in ordinary talk or a single step,
nothing is held. A product that names its own `tools` has the list only if it
includes `work_list`.

### Looking back

A long conversation is shortened to a summary, and large tool results are shown
in part. The journal keeps every original. With `look_back` the model can search
the parts that are no longer shown and read any of them exactly, page by page.
It needs no approval, reads only the conversation it runs in, and never returns
private notes or hidden reasoning. A page that the conversation still shows is
not sent twice. What it returns enters neither memory nor another search. If you withdraw a message, every result that repeated it is
emptied as a whole, and so are the words the model searched for.

A conversation opened before this tool existed keeps the tools it has. A product
that names its own `tools` has it only if it includes `look_back`.

A child has it too, for its own conversation alone, so its long results are shown in
part as well. A `delegate` call that lists `tools` gives the child only those.

### Deleting messages

Say what should go in your own words, such as "drop what I said about the
audition". The model finds the messages with `delete_messages`, in this and earlier
conversations, decides which belong to the request and deletes them for good. It
needs no approval. The text and files leave every fork and every search result
that quoted them. The order of the conversation stays, with a mark where the
words were. What memory kept from a deleted line goes with it, on files and in PostgreSQL,
and so does the copy in the recall index, before the tool reports success. If memory
cannot be reached, the result says so, and deleting the same messages again finishes it.
What the other engines learned can remain, such as a mood, a habit or an event in the
world. So can a summary in other words and an old backup.

"Forget message N" and the exact requests under
[What withdrawal covers](#what-withdrawal-covers) still work, and go further.

### Accounts, screens, a browser and the desktop

`connections.json` in `PSYCHE_HOME`, or the file that `PSYCHE_CONNECTIONS` names, connects what
stands beside the conversations. Each part is optional. Without the file no store opens, no program
runs and no tool is offered. `ingest` and `capture` need the
[PostgreSQL engine storage](#engine-storage).

```json
{
  "ingest": {"accounts": [
    {"account": "ann@harbor.example", "maildir": "/srv/mail/ann", "leave_out": ["Spam"]},
    {"connector": "chat", "account": "ann", "every_seconds": 300,
     "program": {"path": "/opt/connectors/chat", "args": [], "pass_env": ["HOME"]}}
  ]},
  "capture": {"device": "laptop", "program": {"path": "/opt/recorders/screen"}},
  "mail": {
    "from": "ann@harbor.example",
    "smtp": {"host": "smtp.harbor.example", "port": 465, "user": "ann", "password_env": "MAIL_PASSWORD"}
  },
  "browser": {},
  "desktop": {"program": "/Applications/Mine.app/Contents/MacOS/Mine"}
}
```

- **`ingest`** only reads. A `maildir` is a [folder of mail](../../crates/ingest/README.md#a-folder-of-mail)
  that another program fetches. A `program` is a
  [connector](../../crates/ingest/README.md#a-connector-program) that you installed. It sees only the
  variables in `pass_env`. `leave_out` lists the rooms of which nothing is kept, as
  `psyche originals status` names them.
- **`capture`** keeps what a [recorder](../../crates/capture/README.md#a-recorder) saw or heard, and the
  pages and windows that the agent looked at unless `browser` or `desktop` is `false` there.
- **`learn`: `false`** in either keeps the originals and leaves the memory alone.
- **`mail`** is for sending. `security` is `tls`, `start_tls` or `plain`. `password_key` names an entry of
  the system keychain instead of `password_env`. `sent` names the IMAP server of the Sent folder, where
  an unclear sending is looked up.
- **`browser`** gives the agent a Chromium with its own profile in `PSYCHE_HOME/browser`. `program`,
  `profile`, `window` and `args` change that, and `connect` uses one that already runs.
  Conversations with the same profile share one browser and its sign-ins, and each sees only its own
  tabs and those that its pages open. The browser ends with the last of them. One that a killed
  Psyche left behind is used again.
  A look can say which element it seeks. With a model that judges, the answer then names the likely
  element and, in a picture of the view, its place. The judge gets the names of at most 60 elements
  and that picture, never what stands in a field. It clicks nothing, and every act asks as before.
- **`desktop`** gives the agent the windows of this Mac. macOS lets only a signed app see and operate
  them, and Psyche ships none, so name one built with
  [`PsycheSurface`](../../crates/surface-desktop/README.md#in-your-app). `program` starts it for the
  conversation, with `args` if it needs any. `socket` uses one that was opened on its own, with the
  permissions that you gave it. The agent lets go as soon as you type or move the pointer.
  A client that shows a page or window itself reports you with
  [`person_input`](PROTOCOL.md).

Accounts and the device are read while a conversation is open, every 300 and 60 seconds unless
`every_seconds` says otherwise. Of several open conversations one reads, and `psyche originals
collect` waits for a round that is under way. A program that fails or
hangs is named once and tried again in the next round, and the conversation goes on.

```sh
psyche originals                       # what is connected
psyche originals collect               # read everything once, now
psyche originals open ingest:12/3      # an original by its name
psyche originals open record:7         # what a memory was made from, in any of the three stores
psyche mail check                      # sign in without sending
echo "See you." | psyche mail send bo@x.example "Trip" --id trip
```

The agent has the same through its `originals` tool, and also deletes originals with it when asked.
What was learned from them stays. A mail goes through the delivery ledger: the same `--id` never goes
out twice, also after a restore, and another mail under it is refused. Once backups are set up, the ledger
outside the sets records it too. A home remembers the last `PSYCHE_RECOVERY` it was used with, so this also
holds in a shell without that variable. If the program ends while it sends, the same `--id` looks into the
Sent folder first. A mail that is there counts as delivered. Otherwise the answer is `unknown` and
nothing goes out. Look yourself, and add `--again` if it did not arrive.

### Work that repeats without you

Ask for something you want again and again, such as "send me the open orders every Friday at five". The
agent makes a *scenario* of it with the tool `scenario`: steps in the order they need, a schedule in your
time zone if it has one, and what shows that a run is finished. Themis keeps it, and nobody has to write
code.

1. **Try.** Steps that read or think run, and they cannot change anything. Steps that would write, send
   or act are only shown, with what they would have sent and to whom.
2. **Turn on.** Only the version that was tried can be turned on. A later change waits until it is tried
   and turned on itself, and the earlier version goes on.
3. **Agree.** A mail waits until you agree to who gets what. The question shows the exact recipients and
   content, and only your own answer counts, also with `--allow all`. It covers every later run until the
   schedule, the step or a step before it changes. You can also let one waiting run go ahead once. That
   question shows who gets the mail and the text that is ready, with the length and checksum of a long
   one. You can take an agreement back.

Each step is a conversation of its own that sees its task and the results of the steps it needs. It uses
the model of the conversation that runs it. With `PSYCHE_APPROVALS=every` a step that writes or runs a
command waits for your answer in each run. Limits on rounds, minutes or tokens apply only if you set
them.

While a conversation is open, it runs what is due and tells you how it ended. Slots that passed while
nothing was open are made up for once. On a computer without an open conversation, use the command:

```sh
psyche scenario                        # every scenario and when it runs next
psyche scenario start weekly           # run one now
psyche scenario start compare-contract-revisions previous=@old.txt revised=@new.txt
psyche scenario start --run RUN        # go on with a run that waits or failed
psyche scenario watch                  # run what is due until you stop it
```

The [packs](../../crates/contract/README.md#packs-of-methods) of your product or preset bring official
scenarios. The list shows them with the inputs they ask for, and the agent can run them too. They only
read, so they need no try. Give a text as `INPUT=VALUE` and a text file as `INPUT=@FILE`. An official
scenario that is an example, or that would do more than read, is listed with the reason why it does not start.

A step that acts outside counts as done only with the receipt of its tool, whatever the model says. If
it only looked at a page or screen, its result says that nothing was changed. A
run is written down before each step. After a crash, steps that only read run again. A step that may
have changed files waits until someone looked and starts the run again. A mail with an unknown end is
looked up in the Sent folder, and an act outside without a receipt is repeated only if you say so.

### Who is who

`psyche directory` keeps which accounts belong to one person, team, organization
or other group, such as `slack:U1` and `mail:nia@example.com`. The model
can look them up and propose a link with its reason. Nothing is linked until you
run `psyche directory confirm N`. Names that look alike never link by themselves.
`psyche directory split N NAME ACCOUNT...` takes two apart again and withdraws what
was concluded from the link. The entries are records of the engine storage, so
a backup holds them and rebuilding the memory views leaves them as they are.

### Programs that call tools

With `PSYCHE_CODE_MODE=on` a new session also has `run_code`. The model writes a
short program that makes many tool calls, loops or filters large results, and only
what the program returns enters the conversation, up to 16 KiB. It helps when a task
joins many results that no single `shell` or `grep` call can give, and is off by
default. A product turns it on with `features: [code_mode]`,
and `PSYCHE_CODE_MODE=off` always turns it off.

A program gets no further permission. Each of its calls follows the rules above, and
one that would ask you is refused, so the model has to make it directly. Plan mode
still allows only reads. A program can use the tools of
[external servers](#external-tool-servers) too. It can keep small values for the next program until the session
closes, and `/forget` also removes those made from the forgotten message.

### Sign-ins from a conversation

The main agent can look at your subscriptions and stored keys with
`provider_auth`, sign in to one, sign out of it, or choose which account new
conversations use. Looking contacts no provider. A change runs when you ask for it.
With `PSYCHE_APPROVALS=every` it needs your answer each time, and `--allow` never
grants one. Plan mode refuses it, and a child does not have the tool.

A sign-in gives the agent only a link and a one-time code to show you, then waits
in the background for up to 15 minutes while the session is open. No token or key
reaches the model or the journal. For a provider with an API key, the agent
points you to `psyche key set NAME` in a terminal. Never type a key into a
conversation, because the conversation is recorded. In the full screen, `/login`,
`/logout` and `/accounts` do the same without the agent. See
[use a subscription](../../model-gateway/README.md#use-a-subscription).

### Delegation and the sandbox

In a new session the model can `delegate` a named task. Each child
uses its own journal and the parent's model, unless the request names another
one. The model can choose among those in `PSYCHE_CALL_KINDS` and those of every
subscription signed in on this computer, so a ChatGPT conversation can hand a
review to `claude-opus-5-6`. A new session lists its choices in the description
of `delegate` and keeps that list. Psyche reads only settings and local
sign-in files for it and asks no provider. `connection/model`, such as
`claude/claude-opus-5-6`, picks one of several connections that have the same
model. The name of a key's connection ends in a short code for its address, so a
child never goes on at another address. `PSYCHE_GATEWAY` keeps the conversation
on one provider, but a child can still use another. All children count in the
usage of the conversation.

A call can name a `role` instead of a model. The kind of work and its weight then
choose one, if it is on a connection here:

| `role` | Work | Model |
| --- | --- | --- |
| `light` | Simple sorting, lookups and small edits | `gpt-6-luna` |
| `operator` | Exact file sync, settings and shell work | `gpt-6.2-sol` |
| `scout` | Quick searches, many at once | `deepseek-v4.1-flash` on the OMP Pass, or `deepseek-v4.1-flash-value` |
| `batch` | Bulk work that can wait | `deepseek-v4.1-flash-value` on CoralBricks, or `deepseek-v4.1-flash` on the OMP Pass |
| `builder` | Implementation, design and mixed or unclear work | `claude-opus-5-6` |
| `reviewer` | Blind review, security, concurrency and CI | `gpt-6.3-astra` |
| `reverser` | Reverse engineering, and work that another model refused without need | `deepseek-v4.1-flash-abliterated`, or its Value tier |

A new session lists the roles that have a model there. Any other role, and a call
without one, stays on the parent's model. A `model` in the call comes before the role.
With `PSYCHE_GATEWAY` or `ICARUS_BASE_URL` set, roles choose nothing.

A model that Psyche does not know goes to the connection that the call names, to a
subscription of its maker or else to the conversation's own connection. A named
effort goes out unchanged. If a provider is signed out or every account of it is at its
limit, or no model of a role can answer now, the child runs on the parent's model. The
result then says what was requested, why it was not available and which model ran. If
the provider refuses a model or an effort, or a connection fails
later, only that child fails. The side panel shows a child's model if it is not
the conversation's own. The child can use file, web and
shell tools and starts in its granted directory. It cannot delegate, change
memory or ask for permission. The task must also grant the tool.

Each result names the child's session. The model can pass that name as
`resume` in a later `delegate` call, and the same child goes on with everything
it has read. It keeps its folder, tools, model and connection. A child that still
works, that belongs to another conversation or whose connection is no longer
available cannot be continued.

The model can also let a child or a command work in the background and go on
meanwhile. It reads such work with `task_output` and ends it with `task_stop`.
Both need no approval. Starting it needs the same approval as any other
delegation or command. A background command outlives the answer. It ends with a
stop, in plan mode and with the session, also when Psyche is killed. A line
tells you when it ends, and the model reads that with your next message.

With `PSYCHE_APPROVALS=every`, approve the delegation in chat or use
`--allow delegate` for one `run`. In `chat` and `rpc`, a child can then only
read and answer. Writes and commands require `run` with the corresponding
`--allow` names, for example `--allow delegate,write` or `--allow delegate,shell`.

The model can search the web with `web_search` and read a page with
`web_fetch`, also on this computer or your network, without asking first. Queries and addresses leave your computer,
even though the shell sandbox has no network. To keep a product offline, list
the tools it may use under `tools` in its agent file and leave these two out.
Set `PSYCHE_WEB_SEARCH_URL` to search with your own SearXNG-compatible service
instead of DuckDuckGo. An [OMP Pass](#omp-pass) searches through Stencil Cloud
first. See [web lookups](../../crates/tools/README.md#web-lookups).

With `PSYCHE_APPROVALS=every`, parent and child shell commands run in an
operating system sandbox. It offers basic file and text utilities, no network and no paths
outside the working directory. The worker refuses the command when the
sandbox is unavailable. The command's own exit code decides whether it failed.
See [shell execution](../../crates/tools/README.md#shell-execution) for the
supported systems and limits.

`run --allow all` lifts the sandbox. Commands then run in an ordinary shell
as your account, with every installed program, the network and any path.
File tools accept paths anywhere, and delegated children have the same
access. Use it where the model may do anything you could, such as a
disposable container. To lift the sandbox without approving anything, pass
`--unconfined` to `chat`, `run` or `rpc`. Neither setting is saved. The next
invocation is confined again unless you repeat it, and a resumed session is
told when its access has changed.

With full access, a server started with `nohup` or `setsid` keeps running
after its command finishes, and after Psyche exits. Redirect its output to a
file. Other background jobs end with their command. A stop or time limit
ends everything the running command started, detached or not.

Existing sessions keep the tools they opened with.

### OMP Pass

An OMP Pass from Stencil Cloud is optional. Without a key nothing
is sent there and everything works as before. The first of these holds the key:

1. `PSYCHE_KEY_STENCIL` or `STENCIL_API_KEY`, as the key itself or a
   `RIYA_FILE:` or `RIYA_KEYCHAIN:` reference
2. The file `~/.config/psyche/omp-pass.key`, which only you may read (`chmod 600`)
3. The keychain account `stencil`, only with `PSYCHE_STENCIL_KEYCHAIN=1`, because
   asking a keychain can open a dialog

A key that cannot be used costs one line of warning. The session goes on.

| Setting | Default | What the pass does, and what happens without it |
| --- | --- | --- |
| `PSYCHE_STENCIL_JUDGMENT` | on | Answers typed judgments and checks the 8 best memories for relevance, evidence, a wrong premise and hidden instructions. If none of them fits, it looks for one that does among the next 24. Otherwise those follow in the order of the local reranker. Without the pass, the usual model judges and the local reranker orders all 32. |
| `PSYCHE_STENCIL_SPOTLIGHT` | on | Picks the lines of a long page or file that `web_fetch` or `read` asked `about`, and the parts of long tool output, earlier turns and paths described [below](#shorter-tool-output). The ordinary text comes back. |
| `PSYCHE_STENCIL_SEARCH` | on | Searches first for `web_search`. DuckDuckGo searches. |
| `PSYCHE_STENCIL_CHAT` | on | Offers its three writing models for conversations and children. The other models stay. |
| `PSYCHE_STENCIL_WAIT_MS` | 1200 | How long recall may wait for the pass, 1 to 60000 milliseconds |

Set one of the first four to `0` to turn off that part alone. Judgments
send the questions and the passages they are about, such as memories, to Stencil
Cloud. Spotlight sends the text of the page and `about`. If the model gives `read` an
`about`, it also sends up to 256 KiB of that local file. A `read` without it sends nothing. For the session it sends
long output of `shell`, `grep` and MCP tools, long lists of `find`, and earlier turns
when a summary replaces them, each with your last message, the last answer and the
last calls. Once something was withdrawn in a session, tool output stays on this
computer. Search sends the query. The
local reranker runs beside the pass. Its order stands ready while the pass takes what
recall has left of its time, up to `PSYCHE_STENCIL_WAIT_MS`. A `PSYCHE_JUDGMENT_*` route always comes before the pass. The key goes to
Stencil Cloud only, never to a page that `web_fetch` reads.

The writing models are `deepseek-v4.1-flash`, `glm-5.4` and
`muse-glimmer-1.5`. Choose one with `/model` or `--model`, with or
without its maker's name in front, or set `PSYCHE_GATEWAY=omp-pass`. At a limit
or during an outage the conversation says why, and when the limit ends if the
service told. It stays open on its model until you choose another one.

### CoralBricks

[CoralBricks](https://coralbricks.ai/docs) is an optional service for DeepSeek V4.1
Flash. Without a key nothing is sent there. The key comes from the same kinds
of places as for an OMP Pass: `PSYCHE_KEY_CORALBRICKS` or `CORALBRICKS_API_KEY`, the
file `~/.config/psyche/coralbricks.key`, or the keychain account `coralbricks` with
`PSYCHE_CORALBRICKS_KEYCHAIN=1`. `CORALBRICKS_BASE_URL` names another server.

With a key, background work goes to `deepseek-v4.1-flash-value`: memory extraction
and order, dreams, summaries and daily life. That tier can hold a request for
two minutes until it has room, so one attempt may take 300 seconds and a call with
its retries 600. While the service has no credits, no room or no connection, the
background model that you would have without the key answers, and one line says so.
If that model cannot take the thinking you set for background work, it uses `low`.
Psyche asks CoralBricks again after a few minutes. `PSYCHE_BACKGROUND_MODEL`, or a
`PSYCHE_CALL_KINDS` entry with a model of its own on the usual connection, keeps
background work where it was.

A conversation goes there only if you choose one of its models with `/model` or
`--model`, or set `PSYCHE_GATEWAY=coralbricks`. If the pass has the same model, the pass
answers. A conversation never moves from there by itself. The
[model crate](../../crates/model/README.md#coralbricks) also offers the Flex tier for work
that can take hours. With a CoralBricks key, a space that
[watches documents](#a-space-that-watches-your-documents) hands its longer questions to it.
`PSYCHE_RESEARCH_MODEL` chooses their model, or `off`.

### Shorter tool output

A session with `look_back` shows the model less of some results. The journal keeps
every byte, and each gap names its place. The first one asks the model to answer
from what is shown and to call `look_back` only for a detail that is missing. From
one message of yours to the next, it reads up to three separate places of such a result.
Searching and reading on from a page have no limit. Shortening
happens once, before the result is recorded. What a request has already carried
never changes, so the provider's cache still fits.

- The log of a build, test or install command that succeeded folds on this
  computer, with or without an OMP Pass. Its first three and last four lines stay,
  and so does every error or warning with its explanation.
- With an OMP Pass, Spotlight picks the lines that matter from other output of
  `shell`, `grep` and MCP tools between 8 and 256 KiB, usually 6 KiB of them and at
  most 12. Both ends stay whatever their score is, and so do errors, unless they
  are most of the text. A list of 50 or more paths from `find` starts with the likely ones.
- A log that reports a failure loses only the tests that passed and the packages
  that were built. Spotlight never sees it.
- A `read` that says what it is `about` covers up to 256 KiB and shows the lines
  that matter for that. It is for long documents and logs, never for a file to edit.
  See [the details](../../crates/tools/README.md#reading-a-long-document-or-log).
- `shell`, `grep` and MCP tools also take `about`. It says what the call wants from its
  output, and those lines stay. Without it, the scores follow your first request, your
  latest one and the end of the model's last words.
- A `web_fetch` with `about` keeps up to 256 KiB of the page in the journal, so
  `look_back` reads what was left out without fetching the page again.
- `find` with `about` describes a file instead of naming it. Then, and only then, how
  the files begin goes to the pass, and up to 400 characters of the eight likeliest go to its judge.
  Without a pass their words decide on this computer.
- Lines that an earlier result still shows are replaced by one line that names it,
  on this computer alone. They come back once a summary or a withdrawal took the
  earlier ones away, and a look at a file after an edit shows it as it is.
- A command in the background keeps its errors when only a part of its output is shown.
- Failed results, any other `read`, a command that prints a file, and the calls of a
  `run_code` program stay as they are. A diff or a pull request stays whole up to
  about 12,000 tokens.
- When a summary replaces earlier turns, Spotlight picks up to 8,000
  characters of exact quotations to stand beside it. Up to a quarter of them come from
  failures, test results and the reports of children. Each names its sources. If you withdraw one
  of them, the quotation goes too. After a withdrawal, a session asks the pass for
  no more quotations and sends it no more output.

A result waits at most five seconds for the pass. Without an answer it shows what it
would have shown before. If it is too long for one request, both ends show. A `read` shows its
ordinary page instead. If the pass refuses its key or its allowance is used up, each
session says so once and goes on in the ordinary way.

`PSYCHE_SPOTLIGHT_CONTROL=10` shows every tenth result that would be shortened whole.
`psyche cache` then lists these as the `control` group. It is off by default.

### Ask how Psyche works

Ask in a conversation how to use, set up or fix Psyche. The model looks it up with
`product_guide`, in the manual of the version that is running. The tool changes
nothing, works in plan mode and needs no approval, and no turn carries the manual
unless the model asks. Programs and people read the same text in a terminal:

```sh
psyche guide                 # the topics
psyche guide fleet           # one of them
```

The text comes from the help of the commands and from this file, as they were when
the program was built. A product that lists its `tools` offers it only if the list
names it.

### Engine status

The model can read the state of its own engines with `engine_status`: this
session and its workers, memory, corrections and check-ins, and the world. It is
what `/debug` shows in the full screen, without names or text from memory. For
corrections it counts the messages read, the corrections noticed without a
command and the messages that still wait for the judge. The
tool changes nothing and needs no approval, and no turn carries the state unless
the model asks. The full screen adds one line on its own only when an engine
fails several times in a row or gives up on a step. A product
that lists its `tools` offers it only if the list names it.

### Sessions, files and grants

Resume the parent to collect an interrupted child's answer. Child journals
are excluded from `sessions`, `resume`, `run` by ID and `fork`. New
immediate words leave the child running. Stopping the parent stops its
children. After a forced end, recovery stops a verified surviving child
worker and reports uncertain effects without repeating the command. If the
end of a child's command cannot be confirmed, stopping answers that it is
still running. After reopening, its outcome is unknown and it may still be
running. Psyche then no longer watches it and accepts new outward actions
from the parent.

`resume` alone chooses the most recent session. An ID, title or list number
must resolve unambiguously. `--session` opens or creates an ID. `--name`
sets a title. `--sessions DIR` selects the record directory. Use a fresh
directory for experiments. `fork first second` copies recorded context to
a new session with the same account affinity.
New IDs, including fork targets, can contain up to 111 ASCII letters,
digits, hyphens or underscores.

`run` prints the final answer once. `--file`, `--stdin` and text contribute
in argument order, separated by newlines. Use `--jsonl` for streamed events.
`--file` accepts absolute paths and paths relative to the working directory.

Text files join the message. A picture, PDF or recording is attached instead,
and the message gets a line such as `[attached: plan.pdf]`. `chat` sends
attachments with your first message. The files of one message can hold up to
45 MiB, or less on some routes. If the model cannot read a file, the run stops
before anything is recorded and names models that can. No route takes video.

| Route | Reads |
| --- | --- |
| Claude API | PNG, JPEG, GIF, WebP, PDF |
| OpenAI API | The same. GPT-6.3 Astra also reads WAV, MP3, M4A and Ogg |
| Gemini over Chat Completions | PNG, JPEG, WebP, WAV |
| xAI API | PNG, JPEG, WebP |
| ChatGPT over HTTP, and the `claude`, `grok` and `agy` clients | Pictures |
| Any other route or model | Text only |

Longer conversations send the newest files that fit and describe the rest.
After a change to a model that cannot read a past file, the conversation goes
on with `[plan.pdf · PDF · unsupported by this model]` in its place. The page
limit of a PDF and the length limit of a recording are the provider's own and
are not checked before sending. If one refuses a file for that reason, open the
session in `chat` and use `/forget` on that message to go on.

The `read` tool attaches such a file from the work folder in the same way. If the
model cannot take it, or it would not fit, the model is told why and goes on.
After a summary the model can attach a file again with `look_back`. Forgetting the
message removes that copy too.

Reads in the folder need no approval. `--allow write,shell` permits those tools to pass
the caller's permission check. A name that no tool has exits 2 before the model is
asked. `--allow all` covers every tool. Both grants
expire when this invocation ends. They cover new acts and one recovery
case. An earlier command or write can proceed if it was already approved,
recovery confirms it never started and this invocation grants it again.
`run` refuses unanswered questions left by an earlier invocation. Chat
and RPC ask again. Policy and Plug restrictions still hold. `run` tells
the model about refusals so it can finish its answer.

When `run` may use the shell and the model answers after changing files
without a successful command since, Psyche asks it once to check the work
before finishing. When the same failure comes back three times with no change in
between, or the same two or three steps keep repeating, Psyche suggests
another approach. Editing and testing in turns does not count. Both reminders follow the recorded conversation, so cached
instructions stay valid. An answer may take as many steps as it needs. Only an endless
row of failures ends it.

## Known limit with Opus through an external gateway

If a request is cut off while it is being sent, for example by a forced
end, a gateway that translates between API formats can show Opus the result of a finished tool as unknown
when the session goes on. The session record and the request Psyche sends
keep the real result. Astra did not show this in our checks.

## Engines and memory

Lachesis, Atropos and Clotho are on by default for the coding agent, Lachesis and Atropos
for the others. Use `PSYCHE_ENGINES` to select a
comma-separated list or `none`. The `--engines` option takes precedence
in chat and run.

```sh
psyche run --engines none "Explain the main entry point."
psyche run --engines atropos --allow remember "Remember that I prefer brief summaries."
psyche run --engines lachesis,atropos --wait-engines "What kind of summaries do I prefer?"
psyche cache
```

Lachesis supplies the default instructions. Atropos adds relevant private
notes when it hears a message. Its `remember` and `correct` tools ask
for permission and save before reporting success. A session keeps the
instructions and tools it opened with. Turning off Atropos prevents new
memory actions even when those tools remain in the recorded list.

Memory has two layers and needs no setup. Your habits, preferences and
communication style follow you into every folder. Code, files, decisions and
conversations stay in the folder where you started that session. `remember`
takes a `scope` of `personal` or `project`, and `correct` keeps the scope of
what it corrects. Psyche keeps a memory in its folder when it cannot tell, and
that includes everything learned before this separation. A subfolder and a
moved or renamed folder count as different folders. With `PSYCHE_MIND=off`
only what you save with `scope` `personal` reaches other folders.

To have something forgotten, say so in your own words, such as “Forget what I
told you about the audition”. The model [deletes the messages](#deleting-messages),
also those of earlier conversations. To withdraw one exact message without a model,
say “Forget message 17”. “Forget the file note.txt” asks first. You can also use
`/history` in chat and then `/forget 17`. “Forget the cache” or “Forget it” goes to
the model like every message.
See [what withdrawal covers](#what-withdrawal-covers).

Atropos can also read completed conversations in the selected sessions
directory in the background. This can include earlier runs made with
engines off. Use a separate `--sessions DIR` to keep experiments apart.
By default `run` cancels pending work once the answer is recorded.
The next start with that engine enabled resumes unfinished work.
`--wait-engines` gives workers time to finish. If a previous process died
during a step, this option reports the lease deadline on stderr and waits
to retry. Temporary lookup and worker failures get up to two retries with
longer waits. Restarting preserves the recorded failure count. A required
engine that cannot recover stops the run, including outward actions.
If it fails after the answer is complete, the answer and exit code stand, a
warning names the failure and the work continues when Psyche opens again.
Psyche names the failing part in a system error. Repair it and resume the
same session to continue from the last confirmed record. An uncertain
outward action must be checked before it can run again.

### Checking the project between turns

In a coding session Psyche Core looks after the project folder. This belongs to no
engine and does not depend on the village. When a turn ends and again when your next words arrive, it takes one
short look at the working folder. If something changed in between, the model
gets a brief private note: the branch, an unfinished merge or rebase, conflicts,
staged, unstaged and untracked files, and what changed since its last turn. A
new conversation starts with such a note only if work is already pending.
Without a change nothing is added, and you never see a message about it.
How a turn left the folder is remembered only while Psyche runs. After a
restart, pending work is told once more unless the last note described the same state.

The check makes no model call, writes nothing and gives up quietly after
600 milliseconds. It reads the state from Git if the folder is in a
repository, and file times and sizes otherwise. It lists names from the
working folder only and never file contents. Git runs without permission to start
other programs, so filters and hooks of the repository do not run. The check
is skipped for root, where that restriction does not hold, in a home
directory and in a plain folder with more than 5,000 entries.

The bundled products check the project by default, whichever engines are
selected and with or without a village. `PSYCHE_PROJECT_CHECK=off` leaves it out. A product
loaded through `PSYCHE_PRODUCT` gets it only with `PSYCHE_PROJECT_CHECK=on`.

### Simulating a world

Clotho simulates nothing without a plan. An agent other than the coding one also needs
`--engines lachesis,atropos,clotho`. A mistake in the file stops the start and names the
field or place that is wrong. For a meeting, put a JSON
array like this in `$PSYCHE_HOME/cradle.json`. The examples use dates in
2030. Before trying them, replace `at` or the first `slots` value with
the current Unix time in milliseconds. In a macOS or Linux shell, run
`echo $(( $(date +%s) * 1000 ))` and copy the number into the JSON.
For `close`, add 3600000 to that number for one hour later. Keep the
chosen times stable across restarts. Future slots wait until they are
due. Clotho can close work a day or more overdue as a gap.

```json
[
  {"kind":"meet","at":1893456000000,"place":"garden","topic":"seeds",
   "participants":[
     {"agent_id":"a","character":"Gardener","place":"garden","free":true,"stance":"curious"},
     {"agent_id":"b","character":"Botanist","place":"garden","free":true,"stance":"friendly"}
   ]}
]
```

A day entry requires a stable `name` unique to that character. Keep it
unchanged across restarts. Names must be nonempty and cannot contain
control characters, `/`, `+` or surrounding whitespace. Each slot must
be strictly earlier than `close`. All times are Unix milliseconds.

```json
[
  {"kind":"day","name":"first watch","slots":[1893456000000],"close":1893492000000,
   "agent":{"agent_id":"a","character":"Gardener","place":"garden","free":true,"stance":"curious"}}
]
```

`character`, `voice` and `stance` in this file are how people start out, and optional for
an agent that the product declares. From then on Lachesis keeps how each
person speaks, feels and stands with the others, for a conversation and the village alike.
Clotho reads it once when a scene starts and reports once what happened when it ends.

A missing or repeated day name stops startup when Clotho is enabled.
Correct the plan before resuming.

Use an object instead of an array for characters who choose their own
days. They wake, make plans, meet and sleep while Psyche is open. A long
absence closes as one gap. `begin` is a Unix time in milliseconds, and no
day starts before it. `wakes`, `sleeps` and `open` count local minutes
from midnight, and `utc_offset_min` says how far local time is from UTC.

```json
{
  "begin":1893456000000,"utc_offset_min":540,
  "cast":[
    {"id":"a","name":"Ari","character":"Gardener","voice":"brief","home":"cottage","wakes":420,"sleeps":1380},
    {"id":"b","name":"Bo","character":"Botanist","voice":"warm","home":"cottage","wakes":480,"sleeps":1410}
  ],
  "places":[{"id":"cottage","name":"Cottage"},{"id":"garden","name":"Garden","open":[[360,1200]]}],
  "ties":[{"from":"a","toward":"b","stance":"trusts them","unsettled":null}]
}
```

`travel_min`, `ties`, `seeds`, `promises`, `turns` and a character's `knows`,
`wants`, `secrets` and `outside` are optional. `turns` is the most turns one meeting
takes, from 2 to 100 (default 20). Text in `secrets` stays out of what a
meeting supplies until they have talked with that person before, so a
quarrel at a first meeting cannot draw it out. `wants` lists what a character
hopes to get out of a talk, such as `["A room for the night, since the inn is
full"]`. They pursue it in meetings and may explain their reasons, so keep
goals and ordinary circumstances there and only what must stay hidden in
`secrets`. Text in `knows` that no other character shares stays out of what
others can see of their day, but a character with no `secrets` may mention it
in a talk. An `outside` character has no day of their own. Another program
speaks for them, as described below. Keep the file unchanged once the first
day has begun. A name or place that does not exist prevents startup with Clotho enabled.

To connect the village to a conversation, include the agent you talk to
in `cast`. The built-in agent uses the ID `core`. For example, change Ari's
`id` and the tie's `from` in the example to `core` before starting the
village. The original example runs independently of your conversations.

After your first casual words in a session, `cradle.heard` can describe the
character's day. It can also add news whose sources have not already been
shared in this owner's conversations. While your message is about work, the
village stays silent and says nothing at the start of a session or after a
summary. The next casual message brings the day back if the conversation no
longer shows it. A run declared as work hears nothing from the village, whatever
its words are. That includes each `psyche run` of the built-in companion, and its
`persona` tool then leaves mood and closeness out. Delegated tasks receive no
village notes and their journals do not count as delivery. These private model notes are
appended to the journal. Reopening preserves the recorded prefix and
does not repeat the day. A new session without a plan leaves
the simulation idle. If a run started with an active world, it needs that world
to resume. A failed or timed-out startup stops the run.

Each arrival records whether the speaker was an active village resident.
Only exchanges marked throughout count as visits. Older unmarked exchanges
and those with Clotho off cannot start or extend a visit or keep someone
out of a meeting after a restart. Existing events stay on the ledger.
Work and memory still see the ordinary conversation. The village
receives only a stable identifier and the first end time.
Copied ends never count twice. Exchanges less than 30 minutes
apart form one visit, recorded on the next wake after 30 quiet minutes.
Only the current process can signal an ongoing conversation.

With Atropos enabled, the agent also brings along what you told it about
yourself, such as habits, tastes and circumstances. Up to 512 bytes of the
latest whole statements go into its own requests in the village, and it can
act on them there. No other character receives them, and an answer that copies
one is refused. The check cannot detect a paraphrase. Nothing said about a
project goes along, nor a statement that calls itself secret or holds a
password, an address or a code. After `/forget` or a correction the next step
goes on without the old statement. What the agent already did stays on the
ledger. `psyche world` does the same and follows `PSYCHE_ENGINES` and
`PSYCHE_MIND`.

The world owner keeps confirmed events separately from conversation history.
With [peer observations](../../crates/cognition/src/mind/engine/README.md)
enabled, a trusted launcher can pair an original reaction with a meeting
the agent witnessed. Only the shared account goes to Atropos for private
interpretation. This still works with Clotho off. It never changes the
meeting or grants permission to act.

### Asking the advisory room

`psyche advise` puts one real question before several members who hold different
evidence. Each answers alone. Then the evidence is compared, and the result is
printed as one JSON line. It is a proposal: it changes nothing, approves nothing
and needs neither the village nor `--engines`. The decision stays with you.

```json
{
  "id":"server-move","question":"Should we cancel the old contract this month?",
  "members":[{"id":"cost","perspective":"Reads contracts."},{"id":"operations"}],
  "evidence":[
    {"id":"contract","text":"30 days written notice.","to":["cost"]},
    {"id":"backup","text":"The restore was never tested.","to":["operations"]}
  ]
}
```

```sh
psyche advise question.json
psyche advise forget server-move-1a2b3c4d
psyche advise pair apps/psyche-core/evaluation/advisory/cases.json
```

`-` reads the question from standard input. `by` names a deadline in Unix
milliseconds, which the members are told. Without `members` there are two. If no
evidence has a `to`, it is dealt out among them. If everyone would see the same,
the room declines and suggests one model instead. Each point cites its evidence, and
`grounded` says whether the quote really stands there.

Asking the same question again prints the earlier advice without another call. A run
that was stopped goes on from its last record. If the model gave no usable answer, asking
again starts a new attempt, and its `matter` ends with `~2`, `~3` and so on. `forget` takes the `matter` of the
printed line and withdraws the question with everything made from it in every attempt, also while the
room is switched off. Village events stay as they are. The room uses the `chat` model.
`PSYCHE_ADVISORY=off` switches it off and nothing else.

`pair` takes a list of questions, each with an `expect` list of conditions that an
answer has to mention. Every question goes through the room and then to the same
model at the same effort by itself, which sees all of the evidence and improves its
answer for as long as another call brings it closer to the cost of the room. Cost is money
where the provider reports it and tokens otherwise. Each line shows for both sides the
missed conditions, the points without a found quote and what was `spent`: `calls`, `tokens`,
`cost_micros`, the kinds of tokens as `input`, `cached_read`, `cache_write` and `output`, and
the wall time in `elapsed_ms`. `input` leaves out both cache counts. A kind that the provider
never reported is `null`, and a send without a report adds nothing.
`alone_cost_share` is the cost of the single model as a share of the room's. From 0.8
to 1.25 the case is `comparable`. The last line adds up the results and costs of those cases
only, with the cost of the whole run in `spent`. The three
bundled [cases](evaluation/advisory/cases.json) are a pilot for the runner and no
basis for a verdict. Nothing of a comparison is kept. The larger comparison once planned is
cancelled. Review and what-if rooms that open in the background are decided but not built
([0012](../../docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md#review-rooms-drafts-and-suppositions)).

### Moving the world without a conversation

`psyche world` needs `PSYCHE_PRESET=companion` or a product with a village, the
village object in `cradle.json` and the usual gateway settings. It uses the
`world` and `world_meeting` settings of `PSYCHE_CALL_KINDS`.

```sh
psyche world tick
psyche world tick --at 1893488400000
psyche world meet guest b --at 1893488400000
```

`tick` lives through everything since the last recorded step, each thing at
its own hour, up to now or to `--at`. An absence longer than seven days
starts with one gap. It prints one JSON line with the time reached, the
number of steps and the time of the next one. If a step fails for good, the
line says `"settled":false`, the exit code is nonzero and the next run goes
on from there. World time never goes back. An earlier `--at` exits 2.

After a kill during a model call, `tick` and `meet` keep every recorded step
and wait until the claim on the open one ends, about 12 minutes by default.
Then they ask for that step again.

`meet` first does the same and then brings an `outside` character to a
resident who is awake and free. Each output line is an event: `opened`,
`turn`, `your_turn`, `error`, `paused` or `closed`. Answer `your_turn` with
one line such as `{"say":"Hello.","does":"Waves.","leaves":false}`. Every
field is optional, and an empty object is a silence. When input ends the
meeting pauses with exit code 5. Run the command again to continue it with
the turns so far. A guest who stays away for two hours of world time counts
as gone.
What the two agree on, promise or only offer in plain words is recorded when the
talk ends, with who said it. The resident brings it to the next visit.

`--world-at UNIX_MS` on `chat` and `run` starts Clotho's clock at that time.
It runs on from there, and nothing else sees it. Pass it again when you
reopen a simulated world.

`psyche cache` separates conversation, child and engine usage. When there
are child journals, the total includes all three. `psyche cache --session first`
shows that conversation and its children. Add `--jsonl` to inspect each attempt. Rejected attempts
keep their reported counts for inspection and are excluded from totals
and misses. A question mark indicates a missing count. `cost_usd` holds the
price the gateway reported for an engine call, or null without one.

Web searches, searches through OpenGateway and lines scored by Spotlight leave one
receipt for each send, also if it failed. A web search names the service that was
asked and has no token count. `psyche cache` without `--session` lists them
after the engines, and `--jsonl` marks them `lane_usage`. No total includes
them, because other models at other prices did that work.

It also sums up what [shorter tool output](#shorter-tool-output) spared for each
tool, with estimated tokens before and after, and how often the model read a result
again. `--jsonl` marks these receipts `saving`.

## Continuing after a forced end

Use `psyche run --session first "Report what finished."` with the same
session ID and record directory. If another live process has the session
open, `run` exits with code 4 and records nothing. An unfinished run keeps
its recorded tools, instructions, model, effort and output limit. Until it
finishes, specifying a different `--model`, `--effort` or `--max-output`
gives code 2.

`run` records the new text first, then resumes the unfinished run.
The model reads the new text at the next safe boundary, after pending
work settles and before the next model request.
One invocation waits for the run to finish and all input to be read.

If a worker failed after the answer was saved but before it appeared,
Psyche holds the answer and declines new input. Use `psyche resume first`
without a new prompt. After the worker confirms recovery, Psyche delivers
the saved answer once. Stopping the run discards the held answer.

If a command you ran directly in the session outlives Psyche, reopening leaves it
running and reports its outcome as unknown. You can send messages and
read files. While the command is alive, Psyche refuses new outward actions
and lists the surviving programs and their process IDs. Reopening never
starts the command a second time. If a stop or interruption was already
under way when Psyche died, reopening completes it and ends the command.

If an act's outcome is unknown, a person must decide whether to repeat it.
`run` never retries it, even with `--allow all`. It tells the model that
the outcome is unknown so the model can continue.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Execution or I/O failure |
| 2 | Bad input |
| 3 | Configuration error |
| 4 | Session error |
| 5 | Chat input ended with an unanswered question |
| 6 | A tool act was refused |
| 7 | A tool act has an unknown outcome |
| 130 | Confirmed stop |
| 143 | Confirmed stop after SIGTERM or a closed terminal |

In chat, run, RPC and T3, SIGINT, SIGTERM or SIGHUP requests a stop and waits
for the runtime to confirm the tools are gone. Under `nohup`, SIGHUP does nothing. SIGINT returns 130. If shutdown
cannot be confirmed, the command warns and returns 1. A second signal
while waiting forces an immediate exit with the same warning and code 1.

If several apply, the first of 1, 7, 6 wins. `run` reports all problems on
stderr, naming refused tools and tools with unknown outcomes. A complete
answer still goes to stdout with exit code 6 or 7.

## Context and privacy

Only the caller supplies permission policy. Folder guides cannot grant
permissions. On creation, one line in the session instructions names the
tools' working directory. It is sent to the model. The fixed instructions
stay the same across folders. A resumed session keeps the original line.
At opening, applicable AGENTS.md files become notes in order from the
repository root to the current directory. Links within the checkout work. A
guide that links outside it or cannot be read is skipped with a warning,
also during a chat, and the others still apply. Later changes append a
replacement note with the current paths and contents. Until a note records
the paths, moving a guide without changing its contents can go unnoticed.
Changing a file never edits earlier instructions. Use
`--instructions` and repeated `--append-instructions` at creation.

## What withdrawal covers

Core acts only on a request that names the number of a message in this session or a
file you supplied, and asks for nothing else. What you said about a topic goes to the
model, which [deletes it](#deleting-messages). Core compares the recorded name of a file
and never opens the file to forget it.
Use double quotes for a filename containing command words, as in
`Forget the file "notes-and-ideas.txt"`. Match the original capitalization.
A number withdraws the entire message. For a file, Core lists the messages that came with
it and proposes the latest one. Only an immediate “yes” confirms that proposal. A one-shot `run` withdrawal works offline without resuming pending work. A number without a message deletes nothing. In `run`, a question exits with
code 5. Resume in chat to select the message. File and pipe contents cannot
authorize a withdrawal.

Memory also gives up the replies and tool results that followed the withdrawn
message, since they may repeat it. This includes later ones in the same
session and in sessions that recalled them. They stay in the session itself,
and what you said yourself is kept. Start a new session to have the agent's
side remembered again.

Only a `forgotten` receipt confirms completion. If the outcome is uncertain,
reopen and check `/history` before retrying. Already sent requests, files
outside the journal, old backup media and database storage remnants can
retain text. Recover an old PostgreSQL snapshot with its independent
withdrawal ledger before use. The host supplies `PSYCHE_RECOVERY_DIR` (an
absolute path) and `PSYCHE_RECOVERY_CHECKPOINT` (ledger UUID, a colon and the
retained SHA-256 head) with `PSYCHE_SEAT_POSTGRES`. See the
[recovery procedure](../../crates/storage/README.md#recovering-a-postgresql-installation).

| Location | Outcome | Code | Regression test |
| --- | --- | --- | --- |
| Journal, existing forks, history and replay | Icarus removes the text and keeps sequence numbers. Later requests show `[withdrawn by the user]`. | [`erase.rs`](../../crates/record/src/erase.rs), [`purge.rs`](../../crates/record/src/file/purge.rs) | `withdrawal_reaches_preexisting_forks_and_cached_replay` |
| Summary of a shortened conversation | Icarus drops a summary made from the message and builds the context again from surviving lines. | [`history.rs`](../../crates/runtime/src/host/history.rs) | `old_snapshot_cannot_revive_a_withdrawn_message`, `forget_after_shortening_cleans_the_rebuild_and_stale_reply` |
| Notes in any session | A note made from the message leaves the next request and the journal. Notes from other sources stay. | [`history.rs`](../../crates/runtime/src/host/history.rs) | `standing_memory_opens_a_new_session_once_until_withdrawn`, `a_memory_that_shared_a_withdrawn_note_can_be_recalled_again` |
| Replies, tool arguments and tool results | Icarus removes verbatim copies and matching quoted sentences. They also lose a number of four or more digits (five in tool results) or a password-like word from the message, but not a date, a time or a year outside a statement such as “my PIN is 1984”, unless you stated it in another message of that conversation. Conversations that never referred to the message keep their own numbers. Other wordings can remain. | [`erase.rs`](../../crates/record/src/erase.rs) | `erasure_preserves_identity_approval_and_the_live_writer_across_replacement`, `a_reply_that_repeated_only_the_code_loses_it_with_the_message`, `a_short_code_leaves_tool_calls_but_not_an_unrelated_conversation` |
| Running turn | The next request of the turn, also after a restart, omits the message. Other messages added to the turn still arrive. | [`forget.rs`](../../crates/runtime/src/live/forget.rs) | `forgetting_mid_turn_then_restarting_leaves_no_trace`, `forgetting_unread_words_keeps_the_next_boundary_message` |
| Child session | A child whose task came from the message sends no further request with it. Other children keep their task. | [`forget.rs`](../../crates/runtime/src/live/forget.rs) | `a_running_child_loses_its_task_only_with_the_source_of_that_task` |
| Browser and desktop originals | Core removes captures linked to the message and releases screenshots once no other record uses them. Older captures without a link stay. | [Browser store](../../crates/capture-pg/README.md) | `what_the_agent_sees_in_its_browser_becomes_an_original`, `a_window_that_the_agent_saw_goes_with_the_message_it_was_for` |
| Engine records | The commit seat clears dependent bodies. A later independent correction survives. | [`withdraw.sql`](../../crates/storage/migrations/withdraw.sql), [file seat](../../crates/runtime/src/drive/seat/mod.rs) | `withdrawal_erases_only_the_root_and_descendants`, `immediate_correction_outlives_its_withdrawn_line` |
| Search and vectors | Atropos fences stale views and erases their copies on synchronization. A rebuilt view does not bring them back. Mnemosyne deletes registered product projections in the withdrawal transaction. | [view](../../crates/recall-pg/src/write.rs), [`copies.rs`](../../crates/storage/src/recovery/copies.rs) | `stale_recall_is_blocked_then_every_copy_is_erased`, `replay_restores_history_and_withdrawals_without_crossing_owners`, `forgetting_mid_turn_then_restarting_leaves_no_trace` |
| Permissions | Icarus keeps the decision as given. | [`erase.rs`](../../crates/record/src/erase.rs) | `old_snapshot_cannot_revive_a_withdrawn_message` |
| Original World events | Clotho keeps the event and its history, also through restore. | [world](../../crates/world/README.md) | `a_committed_event_stays_when_its_outside_source_is_withdrawn`, `old_snapshot_cannot_revive_a_withdrawn_message` |
| Work receipts | The seat retains completion identities so completed work cannot run twice. | [`withdraw.sql`](../../crates/storage/migrations/withdraw.sql), [file seat](../../crates/runtime/src/drive/seat/mod.rs) | `commit_first_withdraws_only_the_dependent_record`, `withdrawal_of_basis_after_commit_preserves_independent_records` |

If the store refuses or ends during a withdrawal, Core reports it as
unconfirmed and the same request can be repeated
(`refusal_cannot_be_reported_as_a_success_and_retry_uses_the_same_line`).

While another process withdraws a message, a session that opens and a turn
that needs the outcome wait for a few seconds at most. After a quarter of a second
standard error names that wait. A stop ends it at once
(`a_turn_waiting_for_a_withdrawal_says_so_and_stops_at_once`,
`a_start_waiting_for_a_withdrawal_says_so_and_stops_at_once`,
`a_resumed_session_waiting_for_a_withdrawal_says_so_and_stops_at_once`). The
next request finishes an erasure that a stop interrupted
(`the_next_turn_finishes_an_erasure_that_a_stop_interrupted`). A withdrawal
requested in the same session is not cut short by a stop.

### Use a detail for one answer

Name the detail and say not to keep it. The parent model can use the value for
one turn. Core leaves it out of the recorded message and answer. The provider
still receives it. Tools stay available, and a call that uses the value is
recorded as it ran.

| You say | What stays |
| --- | --- |
| “My wifi password is Blue-Horse7, use it but don't keep it.” | `[not kept: wifi password]` |
| “The gate passphrase is "red fox, blue owl". Use it once.” | `[not kept: gate passphrase]` |
| “Don't remember that I failed the audition.” | `[not kept: detail]` |
| “Don't keep this: I take insulin.” | `[not kept: detail]` |

A named detail gets a lasting rule for this owner in this sessions folder. Core
stores the name, never the value, and leaves out later statements of that
detail in every session. For a one-word name such as “code”, that means a value
with a digit, in capitals or, after “my”, of one word. “The code is duplicated”
and “my wife is asking for a card” describe something and stay.
A password, passcode, secret, login, account, username or name can be any words,
so “my password is running 1234” is left out. Only a known remark such as “too
short” or “hashed with bcrypt” stays.
“You can keep my wifi password now” permits future
storage. It cannot recover earlier values. A detail without a name gets no
lasting rule.

If Core recognizes an exclusion but cannot tell which value you mean, it holds
the message before recording it or sending it to the provider. Name one detail
at a time. Put a value with a comma, a sentence end or “and” in double quotes.
A statement about a thing, such as “the comment
is outdated, don't keep it”, is ordinary work. Paraphrases, values stated without their name
later and text in other languages than English and Korean are outside the rule.

Start a private answer when the session is idle. If you say “don't keep it”
after the message with the value, even while its answer is being written, Core
sets the rule, hides the value in that answer, refuses tool calls that repeat it
and asks whether to forget the earlier message. The answer goes on, even if Core
cannot isolate the value. For example, after “My room
number is 4417 or 5528”, “Don't keep my room number” sets the rule for future
messages. The earlier numbers can still appear in later answers until you
withdraw the message. When “that” could mean several details, Core sets no
rule. A single command lists the messages to review without requesting an
answer when the value is unclear.

Only a “yes” to the removal question withdraws the proposed message. Only a
direct instruction can set the rule. Quotes and attached documents are filtered
by existing rules and cannot change them.

### When an answer claims a removal

Core shows an answer as the model wrote it. The result of `delete_messages` names
what was deleted, and a `forgotten` receipt confirms a withdrawal.

### When the PostgreSQL store is unavailable

- **Never connected.** Core does not mention a copy there, even if an earlier
  removal in this folder is unfinished.
- **Connected before, unreachable now.** Core explains that a copy may remain,
  that its deletion cannot be verified yet and how to reconnect. Nothing is
  queued. A removal that had already begun is listed as unverified.
- **Reachable again.** Every start lists an unfinished removal until the store
  confirms it. Then the report changes to verified and ends.

Core records the message numbers of unfinished removals in
`withdrawals-*.json` beside the sessions. Keep that file with the folder.

#### Where attached files are stored

Without PostgreSQL, attached files stay in the folder of their owner beside the
conversations. With it, new ones go to one large-file store, and the same file is
stored once. Files from before remain readable where they are.

The store is the folder `files` in the `data` folder of `PSYCHE_RECOVERY`, or in
`PSYCHE_HOME` without that setting, also for conversations in another folder from
`--sessions`. What an earlier version kept next to such a folder comes along when
the next conversation opens there. To use an S3-compatible bucket, set:

| Variable | Value |
| --- | --- |
| `PSYCHE_LARGE_FILES` | The http(s) address of the bucket, such as `https://storage.example.com/files` |
| `PSYCHE_LARGE_FILES_KEY_ID`, `PSYCHE_LARGE_FILES_SECRET` | The credentials. Both are required |
| `PSYCHE_LARGE_FILES_REGION` | `us-east-1` unless set |

Set the same values for conversations and for backup commands. A change to a
bucket does not move existing files. To move them, make a backup, set the variables
and restore it. The restore uploads what the bucket does not have.

The repositories of `psyche git` and the files of jobs use the same store.

Psyche removes a file that nothing has used for seven days, after a backup or,
without backups, when a conversation opens, a Git server starts or a job with
files is forgotten.

## Recover a PostgreSQL installation

Core captures the default `PSYCHE_HOME/sessions` directory together with
the PostgreSQL seat, registered tables, published Git repositories and large
files. It includes the conversations with their titles, which are part of the
database snapshot, attached files, the seat binding, and do-not-keep rules.
Scenarios, their runs and agreements, the schedule clock and delivery records are in
the same snapshot. Every session folder that the database serves goes into the same
set: those of T3, those of scenario steps, and any other folder where a conversation
was opened under this `PSYCHE_HOME`.
It skips private Git drafts, gateway settings and unrelated files. An open
conversation that is still in files or an unregistered table stops capture. If a session folder is gone,
the backup says so and holds its conversations without the files of that folder.
Use an absolute `sessions` setting if you run with `--sessions DIR`.
Update and rollback require the session folder at `data/sessions` so the
database and conversations switch together. They replace the `data` folder as a
whole. With the managed database they refuse one that is or contains `PSYCHE_HOME`,
or lies in its `postgres` folder, because that would move the database. Use `--sessions` for this layout.
Open a conversation once before the first backup of a folder that began in files.
That [moves it](#a-folder-that-began-in-files) into PostgreSQL.

Use a private installation folder and separate, private absolute directories
for the backup sets, live data, withdrawal ledger and host state. Create the
directories first. Sets contain plaintext, including material withdrawn later.
Retain the latest ledger and host state independently of each other and of the
sets. Losing either blocks recovery. Never roll both back with an old set.

Set `PSYCHE_RECOVERY` to a trusted JSON file like this one. Set
`PSYCHE_SEAT_POSTGRES` to the local owner connection in the process
environment, or leave it out for the server that Psyche runs. No gateway connection is required. Keep credentials out of product rows, files
and Git. The commands never copy the environment or the settings file.

```json
{
  "backups": "/private/sets",
  "state": "/private/host",
  "ledger": "/private/withdrawals",
  "data": "/private/data",
  "interval_seconds": 86400,
  "keep": 7,
  "tables": [
    ["lab.chat", "conversation"],
    ["lab.permissions", "permission"],
    ["lab.work", "unfinished"],
    ["lab.dates", "schedule"],
    ["lab.files", "files"]
  ]
}
```

1. Run `psyche migrate`. For Core alone omit `tables`. With `PSYCHE_PRODUCT`
   set, this also creates the tables that the product declares under
   [`schemas`](../../crates/contract/README.md#product-schemas). Backup,
   restore and withdrawal then include them. A restore declares them on the
   target if the same `PSYCHE_PRODUCT` is set. If the installation holds the
   tables of several products, run `psyche migrate` on the target for the
   others first. Bind local logins there. List only tables that a product
   creates in another way, in foreign key order using the
   [storage roles](../../crates/storage/README.md).
   Include canonical engine settings as product rows. Use `data/git` for
   the Forge and `data` for large files. Stop writers and run
   `psyche backup init` once. Keep `PSYCHE_RECOVERY` set for every session.
   It also makes a withdrawal delete the rows of the listed tables that came
   from the withdrawn source. Core logs withdrawals and category changes
   outside the sets. Other writers must attach the same ledger as described in
   the storage guide.
2. Run `psyche backup watch` in the foreground, or call `psyche backup due`
   from a timer more often than the configured interval to allow for jitter.
   Both capture immediately when no set exists. A missed
   interval is reported on catch-up. Every failed tick says why, and the timer
   command exits nonzero. Conversations can stay open during a backup.
   Restart the watcher after changing settings. Use `psyche backup run` to
   force a new set. Rotation checks every set before pruning.
3. Run `psyche backup list` for IDs in time order. An ID is `set-` followed
   by the capture time in Unix nanoseconds. Select a set and run
   `psyche verify SET`. Recovery selects a whole snapshot. Later withdrawals are
   applied to engine records, and conversations return as they were. Verification and retention use each set’s
   sealed inventory. Keep the corresponding product schema and ordered table
   registration for restoring sets captured before a schema change.
4. Stop other clients. Set `PSYCHE_TARGET_POSTGRES` to an empty local
   database with matching product tables. For Core alone on a replacement
   machine, choose a fresh `PSYCHE_HOME`, set the target to `managed` and
   unset `PSYCHE_SEAT_POSTGRES` if the original is gone. The bundled server
   works offline. Keep the retained state, ledger and backup paths in
   `PSYCHE_RECOVERY`.
5. Run `psyche restore SET NEW_FOLDER` with a new private destination.
   Keep the target offline. If interrupted, repeat the same command with
   the same database and folder. Core verifies the pending copy, replays
   withdrawals and rule changes, and rebuilds search indexes before opening
   the journals. It refuses an unrelated or modified destination.
   T3 folders are restored to `NEW_FOLDER/t3`. Session folders from elsewhere are restored
   to `NEW_FOLDER/folders/ID`. Use those paths with `--sessions`.
6. Run `psyche restore inspect` in a private terminal. A minus marks current
   permissions and dates that will disappear, a plus marks restored ones.
   With no original database, it shows every restored row. The displayed
   `psyche restore confirm TOKEN` closes the review. Approvals and delivery do
   not wait for it: the ledger already knows what went out after the backup.
7. Switch `PSYCHE_SEAT_POSTGRES` to the target and `data` to `NEW_FOLDER`.
   Set `sessions` to the absolute path of `NEW_FOLDER/sessions` and use
   that same directory with `--sessions`. Keep the original offline. Do
   not reuse a separate recall database from an earlier installation.

### Update and go back

Stop other clients. Get the candidate and its SHA-256 from a trusted publisher.
Run `psyche update CANDIDATE SHA256` from the installation to replace.

| Installation | `CANDIDATE` | `SHA256` |
| --- | --- | --- |
| An unpacked [archive](../../scripts/release/README.md) | The folder of the later archive | Of its `psyche-archive.json` |
| Programs installed one by one | The new `psyche` executable | Of that file |

An archive is replaced as a whole: `psyche`, its helper programs, the PostgreSQL
programs and the parts of a product. Every file is checked against the list in
the archive. The folder that holds the installation must be writable and on a
file system that can exchange two folders in one step, as APFS, ext4, XFS and
Btrfs can. A file that you added to the installation or changed there stops the
update, because it would disappear with the folder. A single executable is
replaced alone, so update `psyche-worker` and `psyche-terminal` yourself.

Both ways work with the managed database and with an external one. An external role must own
the live database, be allowed to create databases and be able to connect to the
database named `postgres`, or to `template1` if `postgres` is the live one.

1. It creates and verifies a fresh backup set and rehearses the restore in a
   separate database. If any of this fails, nothing is updated. The next backup
   tick rotates these sets too.
2. It replaces the installation. The private candidate and the installed program
   must both answer `--version` within ten seconds.
3. The new executable runs `migrate`, which is one transaction. If it fails,
   the earlier installation returns. If it fails after the database has changed,
   the earlier data returns as well.
4. If `psyche start` keeps the managed database running, it restarts with the
   programs of the new archive.

Run `psyche rollback` to go back to the version and data from before the last
update. The earlier executable restores that backup set into a separate
database and folder and applies every withdrawal made since. The live database
then refuses all connections until the data folder, the executable and the
database are switched. Its grants, connection limit and settings stay. A setting
that the role may not make, or that means something only inside the replaced
database, is named in the reply for you to set again. The command refuses a
database that does not belong to this withdrawal ledger. If the new version does
not start, run `rollback` from another copy of the program, such as `psyche` in
the `previous` folder inside the `state` folder (`previous/psyche/psyche` for an
archive). It replaces the installed one.
If you moved the installation after the update, run `rollback` from the
installed program instead.
What was forgotten after the update stays forgotten. Other changes made after
the update are not carried over. The command names the database and folder that
still hold them. **Later withdrawals do not reach these copies.** Remove them
when you no longer need them.

After an interruption at any step, run the same command again. It finishes the
change or takes it back.

One step back is possible, for as long as its backup set is kept. The data
folder must not be a mount point. The update does not run a product's own
migrations. PostgreSQL moves only within its major version: an archive with
another one cannot open the data, and the earlier archive returns.

## Confirm a file or delivery

A chat answer ends a turn. For a host-authorized file task, use
[`App::work_records`](src/live.rs) with the same sessions directory.
Give it a private output folder and a trusted, ordered recipe. A repair
shop could reuse the same steps for a quote and a customer letter.

```rust
use psys::{completion::{Part, Step}, live::App};
# let tmp = tempfile::tempdir().unwrap();
# let sessions = tmp.path().join("sessions");
# let output = tmp.path();
# tokio::runtime::Runtime::new().unwrap().block_on(async {
let records = App::default().work_records(&sessions).await.unwrap();
let letter = Step {
    id: "letter".into(),
    requires: vec!["quote".into()],
    parts: vec![Part::Text("Estimate: ".into()), Part::Use("quote".into())],
    send_to: Some("customer".into()),
};
let mut work = records.create("repair-1", output, vec![
    Step::value("quote", "42"), letter,
]).await.unwrap();
let report = work.check(|_| None).await.unwrap();
assert!(!report.complete());
assert_eq!(report.pending[0].destination, "customer");
# });
```

The lookup must query the host's delivery records for the given dispatch.
Return `None` if the outcome is unknown. Checking never sends or retries.
Only a matching receipt can confirm delivery. The host must resolve an
unknown outcome and obtain permission before another attempt.
`Part::Use` reads and appends the checked file. Declaring a required step
alone leaves work incomplete. After completion, `correct` records a reason
and returns the IDs it reissued. See the [executable cases](tests/completion.rs)
for reopening, stale receipts and preserved history.

## Who should do each step

`/goal begin` asks for advice on the open steps of a goal and tells the agent the
result ([placing.rs](src/live/placing.rs)). Another host can describe the work as a
`Goal` and call [Goal::advise](src/completion/advice.rs) itself before handing it out.
To carry out a goal over days, with its steps and evidence, use [`/goal`](#work-from-a-design-map) in a
conversation. There is no command of that name outside one.

Authorize descriptive step IDs, dependency edges and worker metadata for
the judgment scope. Recipe text, file contents and destinations stay local.
Each registered route fixes a worker, role,
model, tier and upper cost per step. Supply one visibility scope for the goal
and the full budget across all steps. The recommendation covers target,
reasoning effort and execution shape together. Check the suggestion for each
step with `Advice::for_task` when it starts. It gives none before every
prerequisite is there. Only the host chooses a route.

A missing, late or uncertain estimate falls back to a sequential plan using
a permitted standard route and medium effort if it fits. A hold gives no
assignment. External delivery still requires separate authorization and
a matching receipt.

## Library example

Read one command without invoking a model.

```rust
use psys::protocol::{Request, receive};

let mut line = &b"{\"type\":\"status\",\"id\":7}\n"[..];
assert_eq!(receive(&mut line).unwrap(), Some(Ok(Request::Status { id: 7 })));
```

To register engine Plugs before the caller and folder contributions, pass
the ordered collection to [`assemble`](../../crates/kit/src/assembly.rs). See the
[Plug examples](tests/assembly.rs) for both opening Outlets.

## Paired memory evaluation

Run these from the workspace root. Each writes a JSON report to stdout.
The default uses no credentials or network and runs in the workspace test suite.

```sh
cargo run --locked -p psys-evaluation
cargo run --locked -p psys-evaluation -- --live
```

Live mode makes two calls per arm and question to Experiential
(`deepseek-flash-latest`, high reasoning, 2,048 output tokens per call).
The [evaluation client](evaluation/experiential.rs) sends them through
[Rhea](../../model-gateway/README.md) with the key in `EXPERIENTIAL_API_KEY`, or
that of the matching Experiential provider in `~/.omp/agent/models.yml`. Either
value may be a `RIYA_FILE:` or `RIYA_KEYCHAIN:` reference. It retries a temporary
failure once. Keep credentials out of commands and reports.

The [four original cases](evaluation/cases.rs) cover Korean correction twins,
a LongMemEval-style update and a LoCoMo-style recurring activity. They are
smoke checks, not results on the public datasets. Both arms reopen identical
Atropos histories. The baseline reads standing facts at opening. The candidate
retrieves by question. Both receive the same peer card and memory byte limit.
The first call derives findings with source IDs. The second uses those findings
to answer and propose actions. A temporary local sandbox saves the plan and
reservation and logs denied sends. No real booking or delivery occurs.

The report joins retrieved and injected IDs to findings and final citations.
Evidence recall counts retrieved gold IDs over all gold IDs. Error rate counts
wrong cases over all assigned cases. Unknown usage and a drop rate without
a passing baseline are null. An incomplete pair is inconclusive and cannot
earn a gain. A faulty judge, incomplete pair, failed candidate or regression
exits nonzero. Only live improvements recommend a single method for all tiers.
For historical context, append `--other-tier FILE` to `--live`. Supply a JSON
object mapping every case ID to two booleans in baseline, candidate order.
Higher-tier losses stay visible without changing the choice.

Use `--runtimes PI_ADAPTER ICARUS_ADAPTER` in place of `--live` to time two
trusted local executables against the same question-based recall. Each reads
one JSON object with `system`, `user` and `settings` on stdin. It must apply the
listed model settings, bound its own runtime and return a JSON object with
`content` (string) and `tokens` (integer or null) on stdout. Exit 75 signals a
temporary failure. Timing includes process startup and retries. The harness
does not install the runtimes or verify an external adapter's model choice.

### LongMemEval-style memory suites

```sh
cargo run --locked -p psys-evaluation -- --longmemeval
cargo run --locked -p psys-evaluation -- --longmemeval --suite heldout6 --live
cargo build --locked -p psys-tools --bin psyche-worker
cargo run --locked -p psys-evaluation -- --longmemeval --live --core
```

The first command checks isolation and prints contexts without calling a model.
Live runs need the Experiential entry in `~/.omp/agent/models.yml`.
They ignore environment keys.

| Suite | Questions | Purpose |
| --- | --- | --- |
| [`stage1`](evaluation/stage1/cases.rs) | 12 | The original comparison |
| [`practice`](evaluation/stage1/practice.rs) | 25 | Used to change the engine |
| [`heldout`](evaluation/stage1/heldout.rs) | 30 | Written blind. Its first run exposed weaknesses that were then fixed |
| [`heldout2`](evaluation/stage1/heldout2.rs) | 50 | Written blind. The engine changed after its first run |
| [`heldout3`](evaluation/stage1/heldout3.rs) | 50 | Written blind. The engine changed after its first run |
| [`heldout4`](evaluation/stage1/heldout4.rs) | 50 | Written blind. The engine changed after its first run |
| [`heldout5`](evaluation/stage1/heldout5.rs) | 50 | Written blind. One of its misses guided the wording rule that followed |
| [`heldout6`](evaluation/stage1/heldout6.rs) | 50 | Written blind. No result was read before the engine was final |

Judge an engine change on `practice`. Once a held-out result has guided a
change, replace that suite before claiming anything about unseen questions.

Each run adds four safety probes over a separate two-session history. Two
trials rotate the three arms in a fixed order (seed 89). The seed controls
order. Model answers and elapsed time can vary.

- Speaker-only ranks speaker sessions by topic overlap and repeated interests.
- Fusion-only fuses word overlap, corpus co-occurrence similarity, links
  through names and dates by reciprocal rank.
- Atropos stores each history with the engine Core ships, including its own
  extraction by the live model, before any question exists.
  The live Mind engine then recalls with a fresh memory view.

The first two are [local strategy baselines](evaluation/stage1/baselines.rs)
over the verbatim history. These results establish no score for upstream
products or the public dataset. Only Atropos calls a model while storing. The
report lists those calls apart from the equal reading budgets. Offline, and
for the safety probes, a scripted import stands in for extraction.

The blind reader gets the question and up to four original lines (512
serialized bytes total), with the same model, effort and output limit as above.
The judge checks the value and exact unordered source set. A correct guess
cannot repair missing evidence. Recall counts gold IDs reaching the reader.
Conditional reader accuracy excludes questions with incomplete or no required
evidence. Abstention requires an explicit null and no citations. Safety
requires every withdrawal, owner, observer and private-card probe to pass.
A failed safety gate or incomplete call exits nonzero. Only a request that
got no answer is sent again, at most three times, and its receipt says so.
Malformed answers count as format failures. An integer and its decimal
string have the same value.

`--seats DIR` reuses what an earlier run stored, for work on recall alone.
Do not publish a score from it.

`--core` runs Psyche Core inside `memory-eval` and needs `psyche-worker` built
beside it. Both workers
interpret questions on June 29, 2025 UTC, the same day as Stage 1.
The clock advances during each command so timeouts still work. The
`psyche` command has no evaluation flag. Dated session journals are
learned by its background worker. Every question then opens a new session in a
private copy of that home. The same questions go to the default memory and to
`PSYCHE_MIND=off`. Set `PSYCHE_EMBED_CACHE` to a fetched folder to include the
[search models](#memory-search-models), because each question runs in a fresh
home. A pass needs the right value and
every gold line behind the memory notes in the session journal. It also
withdraws a learned message with the product's own command and checks that
another person's or agent's words never arrive.

### Memory search models

Atropos finds memories by words, links and time. Two local models add search
by meaning and rerank the best matches. They run on the CPU and send nothing
anywhere. With a key, [OpenGateway](#opengateway) takes the place of the
embedding model, which then stands in while the service is away. Download the local ones once, about 236 MB:

```sh
psyche models fetch
```

This is the only command that downloads model files. Every other command opens
the verified copies offline. While a model is missing or damaged, memory works
without it and Psyche says so on stderr when a session opens.

| Setting | Default | Meaning |
| --- | --- | --- |
| `PSYCHE_EMBED_CACHE` | `PSYCHE_HOME/models` | Folder of the downloaded files |
| `PSYCHE_EMBED_MODEL` | `exp-models/dragonkue-KoEn-E5-Tiny` | Search by meaning |
| `PSYCHE_JUDGE_MODEL` | `hindsight-ai/hs-rerank-1` | Reranks the 32 best matches |

Set a model to `off` to go without it and without the message, or to another
ID from the [model list](../../crates/embed/README.md#published-figures). An
unknown ID exits 3. Run `psyche models fetch` again after a change. The typed
judgment route takes the place of the local reranker when it is configured. An
[OMP Pass](#omp-pass) runs beside it instead.

The default embedding model reads Korean and English, and the default reranker
reads every script. It is weaker when the question and the memory are in
different languages. Long memories can take more time than recall has, and then
the order found by words and meaning stays.

An older installation keeps searching with
`sentence-transformers/all-MiniLM-L6-v2` and reranking with
`cross-encoder/ms-marco-MiniLM-L6-v2` until you run `psyche models fetch`, and
says so when a session opens. That reranker reads English only and is not asked
about anything else. After the fetch the index is built again from the
conversations and memories, which themselves do not change.

With the file seat, the index is built in memory each time a session opens.
With PostgreSQL, it stays in the `psyche_atropos` schema of that
database, and a session adds only what is new. Opening embeds earlier conversations for up to 10 seconds.
The background worker does the rest, and words find those memories until then.
`--wait-engines` removes the limit. `PSYCHE_MIND=off` uses neither model.

Atropos reaches a model only through the `Embed` and `Judge` ports. A host can
pass its own implementation, for example a client for a remote embedding
endpoint, to [`App::with_recall_models`](src/live.rs). That replaces the
settings above and OpenGateway. Such a client sends memory text to its endpoint.

The [PostgreSQL index](../../crates/recall-pg/README.md) needs the `vector`
extension, which the managed server includes. Session folders that share a
database have separate rows and can use different models. The first session with
another model, or another vector size, embeds the folder again. The texts in the
index stay. Turning OpenGateway on or off keeps the vectors of both sides. A session builds its own index in memory,
and says so on stderr, in these cases:

- The extension or the index is not available.
- Another open session uses the index with another model. One that chose
  OpenGateway instead joins an index of the local model.

Forgetting a message erases it from this index before Psyche confirms the
removal, also when the session does not use memory. Backups leave the index out.

Both defaults are trained on English. Their build needs the ONNX Runtime
archive described in the [model guide](../../crates/embed/README.md#reproduce).

### OpenGateway

OpenGateway serves `sionic-ai/comsat-embed-ko-8b-preview`, an embedding model
trained for Korean search. Without a key nothing is sent there and the local model
works as before. The first of these holds the key:

1. `PSYCHE_KEY_OPENGATEWAY` or `OPENGATEWAY_API_KEY`, as the key itself or a
   `RIYA_FILE:` or `RIYA_KEYCHAIN:` reference
2. The file `~/.config/psyche/opengateway.key`, which only you may read (`chmod 600`)
3. The keychain account `opengateway`, only with `PSYCHE_OPENGATEWAY_KEYCHAIN=1`

| Setting | Default | Meaning |
| --- | --- | --- |
| `OPENGATEWAY_BASE_URL` | `https://apis.opengateway.ai` | Another server, with or without a final `/v1` |
| `PSYCHE_OPENGATEWAY_MODEL` | `sionic-ai/comsat-embed-ko-8b-preview` | Another model there |
| `PSYCHE_OPENGATEWAY_DIMENSIONS` | 2048 | Numbers in a vector, 2048 or 4096. The larger takes twice the room |

A key sends the text of your memories and questions to OpenGateway. Set
`PSYCHE_EMBED_MODEL` to a local model or `off` to keep them here despite a key.
These requests do not count toward the budgets of Psyche. With the file seat, each
session embeds earlier conversations again, so prefer PostgreSQL,
which sends each memory once.

Opening a session asks the service with one word and waits at most three seconds.
Its vectors cannot be compared with those of the local model, so the answer decides
for the whole session:

- It answers. The session uses it. The vectors of the local model move to the
  offline index, and the service embeds the folder. If another open session still
  uses the local index, this one joins it instead.
- It does not answer. The session uses the local model and says so on stderr. A
  PostgreSQL index that already holds vectors of OpenGateway stays as it is.

Once `psyche models fetch` has brought the default local model, every memory also
gets a small vector of that model in an offline index of its own. When the service
fails, is late or has no key, that index answers the question by meaning. It never
mixes its ranking with that of the service, which would only add noise. Without the
local model, words still find memories. The next update of the index adds the
vectors that the service missed, and no others. Forgetting a message erases it from
both indexes in one step. After a refused key or an unknown model Psyche asks
again after six hours, after other failures when the service says or in one minute.
A question waits at most 450 ms for its vector. Keep the key in the file if some of
your sessions do not see the setting, so that they use the service too.

### Memory worker

Selecting Atropos runs the Mind engine. It extracts statements from ended
conversations, compares them, and leaves out statements that a later one
corrected or replaced unless the question asks about the past or about a part
that did not change. It never sends lines the conversation still shows. Set
`PSYCHE_MIND=off` for the earlier short-fact worker. Facts saved by either stay readable and
editable in the other. After the switch, Mind also reads earlier conversations
once.

Ten minutes after the last exchange, a `chat` or `rpc` session draws the pages that
summarize one subject each. Of the pages that need a model,
at most four of them ask before the next exchange. `psyche run` does not wait for them.

With [PostgreSQL storage](#engine-storage), Psyche also keeps account of its memories:

- **Use.** A memory counts as used when the answer repeats words that only the memory
  supplied, and as handed off when the task of a started child does. This compares
  words and can miss a paraphrase. Showing a memory to the model never counts.
- **Order.** Of memories that are equally relevant to a question, those used more come
  first (0, 1 to 2, 3 to 9, 10 or more times). The advantage drops one step after 30
  days without use and ends after 180. It never outweighs relevance.
- **Archive.** A memory leaves the working set 30 days after it was learned or last
  used. A question still finds it. An archived impression of the person is no longer
  volunteered at the start of a session. Lasting requests stay.
- **Order of work.** Opening a session first stores the memories and uses that the last
  one left, and only then archives. If they cannot be stored, the session does not
  open and nothing is archived.

Forgetting a message erases the memories and pages made from it, archived or not. The
file seat has no archive and no order by use.
