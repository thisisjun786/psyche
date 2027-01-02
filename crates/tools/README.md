# Session tools

`psys-tools` defines the fixed catalog for a session. `read`, `find`, `grep`
and `ls` can run together. `write`, `edit` and `shell` take an exclusive lock
on the session directory. A call that finds the directory locked says so with
`catalog::WAITING` as its live output, and its time limit starts once the
directory is free. It waits for as long as the other call runs or until it is stopped.
If a host dies, its worker unlocks the directory within a second, also while a
command of that host still runs. A host can use the same catalog for a code editor
or a document assistant. `web_search` and `web_fetch` look up current public
documentation.

Build `psyche-worker` with `cargo build --locked -p psys-tools`. Use
`tools()` at session creation and `Hands::new` with the authenticated session
key and absolute paths to the session folder and trusted executable. Pass
the adapter and a single `Begun` to `Session::launch`. Only record can
issue the matching release after it syncs the launch. A cancelled `finish`
leaves the handle available for `stop`. On restart use `Session::recover`.
An arbitrary shell effect without a receipt stays unknown after termination.

Install the worker and host from the same workspace build. Before sending
a new request, the host asks the launched process for its protocol, its
package version and `catalog::BUILD` on the private metadata pipe. `BUILD` is a hash of the sources
of this crate without a time or path, so a worker from older sources of the same version is found as
well, and building the same sources again changes nothing. A mismatch or missing reply
within two seconds blocks dispatch. Recovery of a previous launch still
uses its saved identity and never resends the request.

## Access modes

| Mode | File paths | Shell |
| --- | --- | --- |
| `with_confinement(true)` | Session folder | Sandboxed `sh` |
| Default | Session folder | Ordinary `sh` |
| `with_full_access()` | Anywhere | Ordinary Bash, or `sh` without it |

Pass the same `Access` to `tools_for` so the descriptions match. Names and
arguments never change. Every mode accepts an absolute path. Outside full
access it must lie in the session folder, and symbolic links are not followed.
With full access the tools follow them. Every mode reads and edits files with
several hard links, as package managers such as pnpm create. An edit publishes a
new file under the given name and leaves the other names unchanged.
Choose full access only when the person asked to run unconfined. The host account's
own permissions are then the only limit.

The host must supply a trusted worker executable and a private session folder.
Name the executable and the journal with [`with_kept`](#kept-paths) if the
folder holds them. Exclude nested mounts and concurrent moves out of the folder. The file tools open
one component at a time without following links. Writes publish by rename.
Interrupted writes may leave a staging file. Edits match the original UTF-8
text exactly, including line endings. If an edit has no match, the error
names the edit and shows the closest lines. Search includes hidden and ignored
files, but `find` and `grep` do not enter folders named `.git`, `.venv`,
`__pycache__`, `node_modules`, `target` or `venv`. Name such a folder, or one below
it, in `path` to search it.
`grep` takes a regular expression and searches for the literal text when the
expression is invalid. It also passes by what a program wrote for another one
(`.svg`, `.map`, `.min.js`, `.min.mjs`, `.min.css` and `.min.html`) unless `path`
names the file. Of a line longer than 2 KiB it shows the part around the first
match and says how many bytes it left out.
`find` matches regular file names without opening the files, so a name
can appear even when `grep` cannot read the contents. Only a call that describes
the file in `about` [reads how each file begins](#finding-a-file-by-what-it-does). Both tools report
permission-denied paths they had to skip in one line. A skipped directory
counts once. `read` and `grep` allow appends to the same regular file while opening it.

## Outbound gate

A host can limit the addresses that one job's programs reach. The gate is off
by default. With `OutboundPolicy::Unrestricted` a command starts unchanged.

`Outbound::open` takes the policy and the trusted worker program. Pass the
result to `Hands::with_outbound`, or start a program with `Outbound::command`.
`AllowList` permits the named hosts and ports through a proxy on this computer,
and `DenyAll` permits none. A worker program of your own must call
`outbound::worker_entry()` first.

- Programs have to use `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`, as Git, curl,
  Cargo, npm and pip do. A direct connection fails.
- It works on x86-64 and ARM64 Linux with Landlock ABI 4. Elsewhere `open`
  refuses a restricting policy and the job does not start without its gate.
- Landlock checks the port of the proxy and not its address, so another server
  that listens on that same port elsewhere stays reachable.

## Reading a long document or log

`read` returns the exact lines of a file. A call can also say in `about` what it
looks for. Use that for long documents and logs only, **never before an edit**:
lines can be missing, and an edit needs them exactly. With a scorer, **the text of
the file goes to that service**, which is Stencil Spotlight with an OMP Pass.
A `read` without `about` never sends a file anywhere and returns what it always did.

With `about` and a scorer, one call covers up to 256 KiB of whole lines from
`offset`, or `limit` lines if the call gives a limit. A text under 8 KiB comes back
whole. From a longer one the model sees the lines that matter for `about`, chosen
as for [other long output](#folding-long-output). The journal keeps all the text
that was read, and `look_back` reads a gap. If the file goes on, the last line
names the next offset. In a log of many megabytes, find the place with `grep` first
and give its line as `offset`.

Without a scorer, without its answer, in a session that has withdrawn something,
without `look_back`, inside a `run_code` program, or if a single line is longer than
256 KiB, the call returns the ordinary page.

A picture, PDF, recording or film comes back whole, up to 45 MiB, as
`ActResult::Attached`. Its contents decide and not its name, and `offset`, `limit`
and `about` do not apply. The runtime saves the original and attaches it to the
result if the model takes that type. Any other file must be UTF-8 text.

## Kept paths

A session folder can be a home folder that also holds the worker and the
journals. `Kept::around` takes files that nothing may change and folders that
nothing may read or change, and `Hands::with_kept` applies them in every access
mode, even for paths outside the session folder and names that do not exist
yet. Links on the way to a kept path and the folders above it cannot be
replaced or moved either.

File tools check each file and folder they opened, so another spelling, a link
or `..` makes no difference. A search counts a kept folder as skipped. The
ordinary shell uses the host account directly in a separate project. Where
the working tree overlaps kept paths or the shell is confined, the system
protects the paths where it can:

- macOS adds rules to the Seatbelt profile. An ordinary shell gets a profile
  that allows everything else. Programs that change their user, such as `sudo`,
  and programs that start a sandbox of their own fail there. `ps` and `top` work.
- Linux covers the paths in a private user and mount namespace, where `sudo`
  fails too. An ordinary shell runs without this protection where there is no such
  namespace, as for root or under Ubuntu's AppArmor default, or when a replaceable
  link leads to a kept path. It can then do whatever your account can, as it can
  from a project folder. The file tools still keep the paths.
- With `with_confinement(true)`, Landlock keeps the paths where Linux has no such
  namespace. That shell cannot add, move or delete entries directly in a folder
  above a kept path, and it can list the names in a kept folder but not read its
  files. If the sandbox is unavailable, the call fails.

`Kept::freezing` adds folders that a shell may read and not change, except beneath
one free folder. Psyche uses it for the original of a disposable copy. macOS holds
them with the Seatbelt profile and Linux with Landlock 3 or newer, and the call
fails where neither works. On Linux such a shell creates nothing directly in a
folder above a frozen one, cannot mount anything or use `sudo`, and can still
change modes and times.

This does not hold a program that asks a system service to act for it, such as
`launchctl` or `systemd-run`. A file that already has another hard link can
change through that name. Use a container for code you do not trust.

## File tool limits

Large batches of long edits share one scan of the original file. Each
matching eight-byte prefix charges the full candidate length against a
256 MiB comparison budget. If many candidates share a prefix and exhaust
the budget, the worker refuses the batch before staging any changes.

Byte-limit notices precede the retained data. If `grep` emits an incomplete
matching line it stops there.

`write` and `edit` require write access to an existing destination. Before
renaming the staged file, both tools check the original device, inode,
size, modification time and change time, including nanoseconds.
They refuse replacement if those values changed. A save between the last
check and the rename can still be overwritten. Filesystems with coarse
timestamps can also miss a same-size save within one clock tick.

A new file gets the usual permissions for the worker's umask. Replacement
preserves the ordinary permission bits. An edit or overwrite
loses the original ACLs and extended attributes and can change ownership.

Each file operation has a 120-second budget starting at dispatch in the
worker, after the session lock. `find` and `grep` return collected rows
with a time-limit notice. `read` and `ls` report a timeout. `write` and
`edit` check before publication and discard staged output on timeout.
New parent directories can remain. A rename already in progress can finish.
Checks run between chunks, directory entries and matching steps. A blocked
system call requires host cancellation.

## Finding a file by what it does

`find` with `about` describes the file instead of naming it, alone or beside a
`pattern`. It leaves out hidden and generated files such as `target` and
`node_modules`, reads the first bytes of the others and orders them by the words of
the description that stand in their paths and openings. With a scorer, **up to 1,000
paths and how each of these files begins go to that service**, and the best come
first. A host can then hand `spotlight::files` a `Fits`. It reads up to 400 characters
around the words of the description in the eight likeliest files. Those that fit move up among the
eight and those that clearly do not move down. None is dropped, and without an answer within three
seconds the order stays. The model sees the first 30, and `look_back` has the rest. Without `about`, no
file is opened and only names are ever scored.

## Web lookups

Both web tools count as reads, because they change nothing. A read-only
child session and a host's plan mode can therefore use them without asking.
Each call still sends its query or address off the computer, even when the
shell is confined. To keep a session offline, leave both tools out of the
list the host records at the opening and refuse them in its gate.

`web_fetch` sends one GET over http or https without cookies or credentials. A page in
another encoding, such as EUC-KR, is read by a byte order mark, its header or
its own `meta` tag. It
follows at most five redirects and reaches what this computer reaches, also a
development server on it, unless the job has an outbound policy. HTML
becomes plain text, other text types stay as they are and binary types are
refused. One call returns at most 40 KiB of whole lines and names the next
offset. A single longer line is cut.

A call can say in `about` what it looks for. If the host gave
`Hands::with_relevance` a scorer, the worker returns up to 256 KiB of the page. The
journal keeps that text whole, and the model sees the lines that matter, chosen as
for [other long output](#folding-long-output). `look_back` reads a gap from the
record, so the page is not fetched again and cannot have changed. The worker reads
the page and the host scores it, so the worker never learns the scorer's key. The
scorer gets what the call is about and the address without its query, and nothing
else of the work. Without a scorer, without its scores, in a session that has
withdrawn something or without `look_back`, the call returns the ordinary page.

`web_search` returns up to eight titles, addresses and excerpts of at most 2500
characters. Stencil Cloud is asked for 8,000 characters in all, so that it picks the
passages itself. A page that a service names twice is listed once. The results come
from the first of these that applies.

1. The host's own service. Pass `Hands::with_search` the address of one that
   answers like SearXNG's JSON API. The Psyche assembly reads it from
   `PSYCHE_WEB_SEARCH_URL`. It may be on this computer and may hold a key.
   Nothing else is asked if it fails.
2. Stencil Cloud, if `STENCIL_API_KEY` is set or the host passes a
   `StencilSearch` to `Hands::with_stencil`. If it fails or takes longer than 12
   seconds, the same call goes on to DuckDuckGo. After a refusal, later
   searches skip it for as long as it asks, for one minute without such a time
   and for six hours if the key is refused.
3. DuckDuckGo's page for browsers without scripts, which can refuse automated
   searches.

The search needs the key itself, not a `RIYA_FILE:` or `RIYA_KEYCHAIN:`
reference. `STENCIL_SEARCH_URL` names another address for the second one, and `off` leaves
the key to other uses. The address and key of a search service reach only the
worker of `web_search`. `web_fetch` never receives them, other tool processes
start without any `STENCIL_` variable, and no result or error repeats them.

Pass `Hands::with_receipts` a sink to get one `LaneReceipt` for every request of a
`web_search`, also if it failed or was stopped. Its `account` is `own`, `stencil` or
`duckduckgo`, and it never holds the query, an address or a key.

A request ends after 25 seconds. Without a network, or after a refusal, the
call fails with its reason and the session goes on.

## Folding long output

[`output::fold`](src/output.rs) names the byte ranges of a long text that a
reader can do without. It needs no network and changes nothing itself. In a
build or test log it keeps every line that can name an error with the lines
around it, the first three lines and the last four. Reports, edits, diffs and
pull requests stay whole up to 12,000 tokens, and a result of a failed call
always does. A fold that saves fewer than 100 tokens is dropped.

[`spotlight`](src/spotlight.rs) decides for a finished call. It reads from the
command whether the output is a log, a file, a change or something else. A log
folds as above. If it says that something failed although the shell ended well, as
in `cargo test; echo done`, it loses only tests that passed and packages that were
built, and nobody scores it. If at least 8 KiB of a log or of other output are
left, a scorer of the host judges up to 256 KiB of its lines within five seconds.
JSON and other lines of more than 1 KiB are judged in pieces of about 200 bytes.
The best 6 KiB stay, and up to 12 KiB if many lines score high, as they do when
someone wants a whole list. Both ends stay whatever their score is, and so does
every error of a log. In other output, where the word can stand on every line,
errors stay while they fit in another 6 KiB. A file stays whole unless a `read`
said what it is `about`, and then shows its ordinary page if it got no scores. Without a scorer or an
answer nothing more is left out, except that output too long for one view then
shows both ends.

`shell` and `grep` take `about` as well, and so do the tools of an external server
whose schema has no field of that name. It says what the call wants from its output
and leads the scores. The output of a command that prints a file or a change is
scored only then. `order` puts 50 or more paths of `find` in the order of their
scores, unless the list says that it is not complete. The caller keeps the whole text and says how to read a gap.

[`repeat`](src/repeat.rs) finds runs of at least eight lines that an earlier result
still shows word for word. It asks nobody, and no scorer gets these lines again. Each
run is replaced by one line that names the earlier result. The caller passes only
results that the next request still carries, without those of a file that was edited
since. Calls with a purpose and the lists of `find` keep all their lines.

`output::telling` names the parts of a log that say what went wrong or how it ended.
The runtime keeps them when it cuts the output of a background command, and
`spotlight::evidence` picks the ones that may be quoted beside a summary.

## External tool servers

[`mcp`](src/mcp/mod.rs) connects to servers that speak the Model Context
Protocol, either a program over its pipes or a Streamable HTTP address. It
supports the revisions with an `initialize` handshake, up to `2025-11-25`. A
server that only speaks the later revision without one is not supported yet, nor
is the older HTTP transport with two addresses. It offers servers no sampling,
no file roots and no questions to the person.

`Servers` connects on first use and decides nothing. A core binds it with the
[kit](../kit/README.md#connect-external-tool-servers), whose gate and journal
come before each call.

- A program starts in the session folder with `PATH`, `HOME` and a few other basic
  variables. Name any further one in `env`. The host's own `PSYCHE_`, `ICARUS_`
  and `RIYA_` variables cannot be passed on. It is an ordinary program with the
  rights of your account, so connect only ones you trust.
- Each call is sent once. If the answer is lost or late, the outcome stays
  unknown and the model is told to check. Only a call that an HTTP server
  refused because its session expired is sent again, in a new session.
- Stopping a call, or reaching its time limit, tells the server and then ends the
  program with everything it started. It starts again when next needed, without
  what it held in memory. A remote server is told, and may still finish. In
  both cases the outcome of a call that was already sent stays unknown.
- Dropping `Servers` ends every program. A program that leaves its session and
  whose parent has ended can escape this, as for the shell below. If the host itself
  is killed, a program sees its input close and is expected to end. One that does
  not has to be ended by hand. The call it had is recorded as unknown.
- A tool is called `server__tool`. A name that some provider would refuse is
  shortened and ends in a digest of the original.

`find_tools` and `call_tool` keep large tool sets out of the opening. The model
looks up what a task needs and gets the definitions as an ordinary result. The
fixed tool list never changes, so the provider's cache still fits. A lookup takes a
`query`, a `server` or up to 50 exact `names`. `detail` is `names`, `summary` with
one signature such as `crm__list(a: {cursor?: string}): {items: {id: string}[]}`,
or `full` with the schemas. A long list goes on with the `cursor` it returned.

A server's `structuredContent` stays data next to its text. If it does not fit the
declared `outputSchema`, it is kept with a warning. A failed call says in its
details whether it reached the server and, for wrong arguments, the signature.
A server's own `readOnlyHint` is never trusted.

## Shell execution

Shell calls run with the caller's environment and working folder by default.
They can access the same files and programs as the caller, so authorize only
commands you trust. The host removes every variable that starts with
`PSYCHE_`, `ICARUS_` or `RIYA_` before launching any worker, then adds the
launch marker.
File workers and explicitly confined shells start with an empty environment
apart from the launch marker and, for a web lookup, the search address. The parent retains the request until the journal has synced the
launch identity. Closing the gate before the last byte leaves the request
inert. The worker protocol is private to the host. It provides no protection
against a user who can already run arbitrary programs as the host account.

Use `Hands::with_confinement(true)` to require shell confinement. Native
x86-64 Linux uses Landlock ABI 6 and seccomp. macOS uses the system
`/usr/bin/sandbox-exec` with a deny-by-default Seatbelt profile. Only the
child enters the sandbox, so the worker can still supervise it. The profile
grants writes in the canonical session directory, allows selected system
executables and their runtime, and grants no network access. Startup
requires listing the root directory itself, which does not grant access
to its subdirectories. Apple has deprecated this launcher. If the launcher
or policy is unavailable, the command fails without an unconfined retry.

A confined shell has a limited set of system utilities, runtime libraries
and read access to the null device.
File contents and directory listings outside the session are restricted.
Some metadata queries can still succeed.

A confined shell needs standalone utilities. On distributions that combine
core utilities into one program that looks up its own executable, those
commands fail in a confined shell but work in an ordinary shell.

The exit status of the foreground command alone determines success, whatever
its output says. When the command exits, the worker ends
remaining background jobs and reports that cleanup. Linux uses pidfds and
a subreaper to track children even when they start a new session.

With full access, a normal exit leaves detached processes running. These have
their own session or process group, or ignore hangups as under `nohup`, and
include whatever they started. The worker waits up to half a second for a
job to detach before ending it. The call returns without waiting for a
detached process to close the output pipe. Later writes to that pipe fail, so
redirect a server's output to a file. A stop or time limit
reached while the command runs still ends the whole tree, including detached
processes. Once a call has
returned, no later stop reaches the processes it left behind.

macOS checks the session, ancestry and inherited launch marker. Unreadable
unrelated processes do not restart the scan. The worker cross-checks child
lists and rechecks previously identified processes. Each signal targets
one PID after a fresh start time check. Darwin cannot pin the PID across
the last check and signal.

macOS can hide a system program's environment even when it inherited the
marker. The shell also inherits a private pipe writer separate from its
standard streams. After foreground exit the worker requires EOF on the
reader before confirming cleanup. If a writer remains, the worker looks
for matching pipe endpoints and checks each holder's identity. An open
pipe with no identifiable holder leaves cleanup unconfirmed.

On macOS, an application opened through a system service can inherit the
launch marker without belonging to the worker's process tree. If the marker
is the only link, the worker reports the program's PID and name alongside
the foreground exit status and leaves it running. It releases the folder
lock, and that program alone does not keep the act alive during recovery.

A daemon that closes all inherited descriptors and detaches before the
worker identifies it can escape cleanup. With only a visible marker it is
reported and left running, just like an opened application. Without a
visible marker it may go undetected. The pipe belongs to the live worker.
After a host crash, `Tools::survivors` inspects a recorded launch without
taking the folder lock, waiting for exit or stopping anyone. If the worker
also died, it checks the original session and its attached descendants.
The list contains PIDs and executable basenames, never arguments or
marker-only programs.

On macOS the list can include likely survivors when the session leader
has died and the kernel returns only the arguments of every surviving
session member. The session ID must match the worker PID, the effective
UID must match the caller and no listed process may predate the worker.
An unreadable process record or a visible environment that fails to
authenticate the session cannot supply this fallback.

XNU reserves the session ID while the session exists. Once it ends, a
later session leader can reuse the number and itself exit before recovery.
The checks cannot exclude that case. This evidence only supports displaying
candidates. Reopening or stopping a leaderless session still requires
authentication. See XNU [PID allocation](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/kern_fork.c#L954-L974),
[session lifetime](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/kern_proc.c#L2849-L2878)
and [environment omission](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/kern_sysctl.c#L1480-L1499).

An empty list confirms exit. A worker alone, an identity race or an
unreadable executable leaves the result uncertain. Keep an uncertain act
unresolved.

A foreground command that shows no sign of life for five minutes ends early
with a reason. On Linux this means no output, no processor time and every
process in it waiting for input from a pipe or a terminal. Whatever waits for a
timer, a reply or a lock goes on, and so does a quiet compiler. Other systems
never end one early.

With `background: true` a command has no time limit unless one is given and
does not hold the session folder. `Running::background` tells the host, and
`Running::output` shows the last 64 KiB. The worker ends such a command when its
host has gone.

The default shell limit is two minutes. The caller can choose up to thirty
minutes. Tool data is bounded by `output::MAX_BYTES` per retained buffer.
This is not a limit on total resident memory of a command. A shell command that
prints more goes on. Its result keeps the first and the last half of the limit,
the number of bytes left out between them and the number it printed in all.
Other tools end over the limit with a partial result. Keep raw
progress private. Pass `Stopped::into_result()` or the result from `finish`
through `into_entry` to record. A confirmed stop is `Cut`, an unconfirmed
one is `Unknown`. The record stores the full text and shows the model at most
48 KiB of one result, the end for `shell` or an interrupted call and the start
for others, with the number of omitted bytes. See `psys_types::output`.

## Programs

`code_mode::CodeMode` runs a model's JavaScript in `psyche-worker --code-mode`,
one process for each program, with [QuickJS](https://github.com/quickjs-ng/quickjs)
inside. The program can compute and propose tool calls over a pipe, which the
runtime [judges and runs](../runtime/LIVE.md#programs). It has no files, network,
processes, modules or timers. The process starts without environment variables
and cannot open a file or start a program.

| Limit | Value |
| --- | --- |
| Source | 64 KiB |
| Computing, without the time tools take | 30 seconds |
| Memory of the program | 128 MiB |
| Text it prints and returns | 16 KiB. A larger value becomes a summary, and longer text is cut with a notice |
| Message of an error it throws | 1 KiB, then cut with a notice |
| One value in `store`, and its key | 16 KiB, and 128 bytes |
| All values in `store` | 256 KiB |

Each call returns `{ok, text, data, warning, error, uncertain}`, with the fields
that apply. `data` is there only if the tool returned structured data. Text is
never parsed on a guess. A failed call also has `code`, `retryable`,
`effect_started` (`true`, `false` or `"unknown"`), `next_step` and, where known,
`expected_signature`. Calls that are awaited together, as with `Promise.all`, go
out together.

The summary of a value over the limit is valid JSON with `truncated`,
`total_bytes`, `item_count`, `keys` with their types, up to three whole rows and a
hint to filter or project.

`store.set`, `get`, `keys` and `delete` keep JSON values for later programs of the
same open session. A program that fails changes nothing.

An endless loop ends at the time limit. The host kills and reaps the process when
the program ends, stops or fails. A program of your own can serve as the worker if
it calls `code_mode::worker_entry()` first.

Run `cargo test --locked -p psys-tools` from the workspace root.
