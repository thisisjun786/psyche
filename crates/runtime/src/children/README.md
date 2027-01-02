# Child sessions

An editor can delegate a review with read access to one directory. A batch
runner can use the same protocol for independent reports. The runtime drives
the loops and owns the session writers. This module uses `psys_types` for
history, grants and entries, and `psys_outlets` for the completion notice.

A host can provide a `Worker` with its own fixed instructions and a kit's
tool list. The runtime intersects that list with the parent grant and task
restrictions. It refuses delegation if a required tool is missing and
rechecks the grant before resuming a child. A dedicated worker keeps its
recorded instructions across product edits. Older sessions that might
contain private parent instructions still stop before replay.

A host with several kits puts a `Worker` for each in `Parts::kit_workers`. A
call picks one with `kit` in place of the default worker and can narrow it with
`mode` or `tools`. The runtime refuses a kit that the host does not offer.

## Dispatch and recovery

1. Hold the authenticated parent writer. Pass its key, run and complete
   `Session::items()` snapshot to `Children::replay`. Rebuild the projection
   after other code writes to that session. Preserve the original answer and
   arguments. Each child requires a nonblank `Block::Call` tool name and ID
   from an answer ending in `Stop::Calls`. Allocate a fresh child session for
   the same owner. Resolve session names through the store. A later answer
   may reuse a settled call ID with a different child session. Use the
   current `pending()` entry to find that session before calling `revive`.
2. Check permission and obtain the matching `Begun` in the host. Pass
   `ChildStarted` to `start` as each call is approved. Its callback must sync the entry
   with `Session::record` and return that exact `Item`. The host adapts the
   async store on a blocking worker. Each failed or interrupted write requires
   reopening and reading the journals before further dispatch.
   `ChildStarted::carry` belongs to the product. This module never reads it
   and returns it in the notification.
3. For each `pending()` child lock its recorded session and pass its key and
   complete items to `revive`. Only a successful empty read permits launch.
   The initialization callback records `Entry::Opened` with the supplied
   `ChildFirst` in `Opening.parent` and its identical grant in `Opening.grant`.
   `Action::Run` starts or resumes that same run and any unresolved work.
   A child session serves one delegation at a time, each in a run of its own.
4. After confirming termination, record `Entry::Ended` in the child with
   `why` set to `done`, `failed`, `blocked`, `cut` or `unknown`, and `answer`
   holding the result. Supply the updated snapshot to `revive`. Only
   `Action::Delivered` permits enqueueing its `notification` for `ChildEnded`.
   The runtime may lose that notification. Never replay it.
   Only `PlugFailed` entries, or the run of a later delegation, may follow the end.

## Continue a finished child

`delegate` takes an optional `resume` with the session of an earlier child. The
result of each call names it as `[child session: NAME]`. The runtime starts
one more run in that child's journal, so its instructions, tools and every
earlier message reach the provider unchanged and only the new task is added.
`Parts::child_brief` words that task and can refuse it, as for a fresh child. It
sees the folder, kit and `read_only` mode that the child keeps, so a child of one
step gets the scope and completion criteria of the next.
The child keeps the folder, tools, model and limits it opened with. The limits
count anew for each run.

The parent's journal records another `ChildStarted` for the same session. The
number of earlier ones gives the run that must end before the new call settles,
so a crash between the two journals never passes an old end off as the new
result. The runtime refuses a child that still works, whose last outcome is
unknown, that another conversation started or that a fork copied, and a call
that also asks for other tools or another folder. It also refuses a child whose
recorded connection the host can no longer open. The parent can then start a
fresh child.

```rust
use psys_runtime::children::{Action, Children};
use psys_types::*;
use std::io;

fn launch(
    book: &mut Children,
    start: ChildStarted,
    mut opening: Opening,
    mut parent_record: impl FnMut(Entry) -> io::Result<Item>,
    child_record: impl FnOnce(Entry) -> io::Result<Item>,
) -> io::Result<Action> {
    book.start(start.clone(), &mut parent_record)?;
    // The host has locked start.child and confirmed it is empty.
    book.revive(&start.call_id, &start.child, &[], |first| {
        opening.grant = first.grant.clone();
        opening.parent = Some(first);
        child_record(Entry::Opened(Box::new(opening)))
    }, &mut parent_record)
}
```

## Conversation order

Approvals, starts and completions may arrive in any order. Provider result
slots follow the order of calls in the answer. An early result
fills its original slot. A later child can finish immediately while an earlier
one runs. `Session::record` syncs the earlier `Entry::Pending` and the later
`Entry::ChildSettled` in one batch. The same rule applies to outward results.
Call `advance` when the conversation itself needs to pass outstanding children.
Process preceding non-child calls in the runtime first.

`psys_outlets::replay` renders `PENDING_RESULT` and appends late settlements
as messages naming the original tool, call, outcome and text. Both entries
remain in the journal. Send the recorded result once. Never add a second
tool result or render a replacement from mutable state.

## Authority and stopping

Resolve roots to canonical absolute directories before recording grants.
The shared subset check covers tools, folder components, turns, retries,
deaths, total deaths and milliseconds. The host charges shared budgets,
restores usage and enforces deadlines. This module checks paths again before
dispatch and pins Unix directory identities for the projection's lifetime.
`ChildGrant` stores only the path. The host must bind the sandbox securely,
verify root identity across reopen and confine every actual tool access.

Serialize dispatch and stop. `cancel` records `Event::Stop` on the initialized
child run. `stop` records it on the parent run and signals every pending child.
Supply a nonblocking callback that cancels the appropriate shared `Cancel`
tokens. Forward stops to descendants and repeat signaling on recovery.
`Action::Stop` requires reaping survivors before recording the end. Discard
late text and preserve an unknown outcome. Acknowledge parent stop only when
all pending children have settled.

Before recording `Ended` for any reason, including `KeepsDying`, collect
every pending child in the owning run. Use `unknown` when the outcome
cannot be determined. An interim `Pending` only fills a conversation slot.
It leaves the child open. After a crash, reopen the owning run and finish
collecting its children there. A different run cannot settle them.

Run `cargo test --locked -p psys-runtime --lib children::` from the workspace root.
