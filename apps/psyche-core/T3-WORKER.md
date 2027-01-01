<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Request a T3 Code review or patch

On x86-64 Linux, Psyche gives one task to another coding agent and checks what comes back.
Icarus journals the task, runs the process and confirms its end.

## Use the T3 Code of this computer

```sh
psyche t3 review 'Look for races in the scheduler.'
psyche t3 patch 'Fix the failing test.' > change.diff && git apply change.diff
```

T3 Code has to be installed, with a sign-in for the model it should use. Name both with `--provider` and
`--model`. `psyche t3 --help` lists the options.

- **Copy.** It works on a copy of the current folder with the changes that are not committed yet, and
  without what Git ignores. The copy has the history and no remote, so nothing it does there reaches your project.
  Outside a repository everything in the folder is copied.
- **Own server.** Psyche starts a T3 Code with data of its own for the task and ends it afterwards. The one
  you have open, its threads and its settings stay as they are.
- **Rights.** It runs as you, with your sign-ins and the network, like T3 Code itself.
- **Result.** A patch is what Git finds changed in the copy, whether the agent committed it or not. A report
  is an answer in a fixed form. Psyche accepts it only after the run is complete and every process of it is gone.
- **Stop.** Ctrl+C ends the work with everything it started, also helpers that left their session. What arrives
  later does not count. Nothing else limits the time.
- **Interruption.** If Psyche itself is cut off, the work ends too. `psyche t3 recover ID` prints the
  result if it had arrived before, and never starts the task again.

The task has at most 4096 bytes together with its envelope. Put more into a file of the project and name it.
Each task keeps its journal, result and log in `t3/ID` of the [Psyche folder](README.md). The copy and the data of its T3 Code
are removed. To use another computer, give the command to [`psyche fleet assign`](README.md#work-on-several-computers).

Products call `T3Worker::code` for the same, with the handles described below. Their executable calls
`psys_runtime::external::supervisor_entry` and `t3_worker::entry` before anything else.

## Use a confined worker of your own

`T3Worker::new` delegates one approved change description
or short diff to a host-installed T3 Code worker. Icarus journals the
delegation and runs the process. A local deterministic caller proposes
only the delegation and the exact task. It uses no model gateway, chat
history, private notes or additional tools.

By default the worker writes a review to `review.md`. Use
`worker.for_patch()` to request a proposed change in `change.diff` instead.
The host chooses the output before dispatch and uses the same choice for
recovery. Applying a patch requires a separate decision.

Use a fresh authenticated session key per task. The host checks the
key and exact text against its current grant, including at release.
Keep that check fast.
Only include material approved for sharing in the task.

```rust,no_run
use psys::t3_worker::{Outcome, T3Worker};
use psys_types::SessionKey;
use std::{path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}};

async fn review(key: SessionKey, approved: String, allowed: Arc<AtomicBool>)
    -> Result<Outcome, Box<dyn std::error::Error>> {
    let worker = T3Worker::new(
        Path::new("/work/project"), Path::new("/opt/psyche/psyche"),
        Path::new("/opt/t3/review-worker"),
        Path::new("/var/lib/psyche/t3"),
    )?;
    let task = approved.clone();
    let (job, mut updates) = worker.dispatch(key.clone(), &task, move |who, text| {
        who == &key && text == approved && allowed.load(Ordering::Acquire)
    }).await?;
    let result = job.finish();
    tokio::pin!(result);
    loop {
        tokio::select! {
            Some(p) = updates.recv() => println!("{}%", p.percent),
            outcome = &mut result => return Ok(outcome?),
        }
    }
}
```

Call `job.cancel().await` to stop a running review. Only
`Stopped::Stopped` confirms exit of the tree. On `StillRunning`, retain
the handle and check cancellation again. Call `finish` to close the
session. Progress is lossy with eight queued updates and never signals
completion. The child has a two-minute deadline.

Only `Outcome::Verified` contains the launch ID and checked path and text.
The host decides whether to publish it. Treat the content as untrusted.
`Refused` has no accepted output. On `Unknown` or an error, investigate
before requesting new work. Keep the state directory private and retain
the session journals, launch proofs and staged files. After interruption
use `worker.recover(key).await` with the original installation and key.
It stops outstanding work and reads the durable outcome without a new grant.
A second dispatch with the same key cannot overwrite the first.

## Worker contract and limits

Supply the trusted Psyche executable (or the standalone `psyche-supervisor`),
a fixed native worker and a separate existing mode-0700 state directory,
all outside writable project trees. Keep their ancestors under host
control for the installation's lifetime. The
[Icarus transport](../../crates/runtime/LIVE.md#external-workers) requires
x86-64 Linux, Landlock ABI 3 or newer and seccomp filters.
The process starts in an empty staging directory without project access,
inherited environment or network. Use a compatible self-contained executable.

The worker reads a single JSON-RPC line on stdin. For example, using a
shortened launch ID, it receives

```json
{"jsonrpc":"2.0","id":"a1","method":"session/prompt","params":{"task":"Review this change","outputs":["review.md"]}}
```

It writes the requested nonempty UTF-8 file in its current directory, emits
optional updates and one matching receipt on stdout, then exits cleanly.

```jsonl
{"jsonrpc":"2.0","method":"session/update","params":{"id":"a1","percent":50}}
{"jsonrpc":"2.0","id":"a1","result":{"artifacts":[{"path":"review.md","text":"Check the empty branch."}]}}
```

Dispatch rejects requests over 4096 bytes before reserving the session key.
This includes the JSON-RPC envelope, escaped task, output path and final
newline. All responses together must stay below 256 KiB. Icarus compares file bytes after reaping
descendants. This single-turn protocol requires a compatible worker.
The [subprocess tests](tests/t3_worker.rs) exercise a mock executable. They
also apply a returned patch with Git, refuse one whose receipt differs, and
stop a worker whose helper has left its session.
Full ACP negotiation is outside this API. The [tests of `psyche t3`](tests/t3_code.rs) use a stand-in for
the `t3` command of version 0.1.18.
