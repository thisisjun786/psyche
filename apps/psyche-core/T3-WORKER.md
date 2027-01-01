<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Request a T3 Code review or patch

On Linux, `psys::t3_worker` delegates one approved change description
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
Desktop interoperability and full ACP negotiation are outside this API.
