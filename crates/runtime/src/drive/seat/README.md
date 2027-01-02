# FileSeat

For tests, engine proofs and folders without a database. This is no database. Each operation reads
a complete JSON snapshot. The trait operations wait up to three seconds for
the lock without blocking their thread, and dropping that wait changes
nothing. Outside a Tokio runtime there is no timer, so the wait instead sleeps
10 ms at a time on its thread and can be dropped between sleeps. `open`, `has_state`, `contents`, `put` and `withdraw` block. Use a trusted local
directory with file locks and atomic rename. Reserve the `.lock` and
`.pending` siblings for this seat. On Unix the writer also syncs the
directory after the rename.
Withdrawal clears the bodies of fallen records in the same snapshot that
hides them. Opening removes abandoned stages and republishes legacy
snapshots containing fallen text. The first new publication stores the
unchanged fence as `fence_v2`. Older writers fail with a missing `fence`
field even if their handle was open before that publication.

This is logical erasure. Filesystems may keep old blocks, snapshots and
backups. Conversation journals and forks retain their text. Standing
records, keys, source IDs and kinds are unchanged.

`contents` returns the whole seat as values for another kind of seat that takes
over. Keep every other user of the file away until that one has it.

Open a file in an existing directory and call `start` on the engine. Outside
sources stand on first sight. Successful claims and commits register their
revisions atomically, so journal readers need no preliminary `put`. Higher
revisions advance the stored revision. A lower one is `Changed`. The optional
`put` also rejects stale revisions. The seat alone creates `record:` sources
at revision 1. Withdrawal is permanent even before the first sight of an
outside ID. A revision change invalidates pending proposals but leaves
earlier records visible until withdrawal.

`Step.basis` must stand at claim and again at commit. Withdrawing only that
basis later leaves the committed record readable. After commit, withdrawal
propagates through `Proposal.made_from` and its descendants. The proposing
engine must include every contributing source there. For example, a step
can check a whole stretch while a record depends on just one quoted line.

The seat numbers a step's records consecutively. Its completion takes the
last of those numbers, or the next number alone for an empty step. This
advances `seen` even when there is nothing to read. One snapshot publishes
the records, completion and driver disposition together.

`fallen_since` numbers the withdrawn source first, then newly fallen
descendants in record order. The revision is the last known revision or
zero for an unseen outside source. Older snapshots kept only tombstones.
On upgrade, outside tombstones are ordered by ID with revision zero, then
record tombstones by record number with revision one. Old record numbers
remain the completion numbers. The next update persists the reconstructed
history and all subsequent withdrawals append to it.

Keys and retry counts are scoped by engine and owner. Expiry permits takeover
at the next `claim`. The commit contract supplies no clock, so takeover fences
the previous holder. `Proposal.at` is event time. By default the seat accepts
any nonblank kind and preserves body text verbatim. Apply `with_kind_policy`
on each opened handle to restrict kinds by engine and owner.

A later database seat also needs `psys_outlets::seat::DriverSeat`. Run both the public
outlet kit and `drive::seat_test::check`. Store the last consecutive give-up
keys per engine and owner in the commit transaction. The third key halts
that owner. A committed answer clears the count. A ready proposal, rejected
answer, withdrawal or restart leaves it alone. Only the caller's explicit
`DriverSeat::resume` lifts a halt. A hold more than twice its original
duration ahead of the supplied time can be reclaimed after clock rollback.
