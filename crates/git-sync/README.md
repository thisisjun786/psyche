<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Git sync and merging

`psys-git-sync` is the Git adapter of the **Core Slot**. Any core can use it to keep a repository in
step with another host and to merge finished work on the checks of its exact commit. It needs the
`git` program, no database and no other Psyche package. The Git server of an installation is a
different part, in [`psys-storage`](../storage/README.md#the-git-server).

Every push, pull request and merge here is an outward act. Whether it may happen is the core's decision.

| Module | Use |
| --- | --- |
| [`checkout`](src/checkout.rs) | Fetch, rebase, merge and push in any checkout, with the person's own Git settings and sign-in |
| [`mirror`](src/mirror.rs) | Bring a branch here and the same branch elsewhere in step |
| [`landing`](src/landing.rs) | Merge a proposal if the checks of that very commit passed. `Host` is what a code host has to offer |
| [`github`](src/github.rs) | `Host` for GitHub and GitHub Enterprise: check runs of GitHub Actions, pull requests and merges |
| [`journal`](src/journal.rs) | What went out, written down before it goes |

## Sync a branch

`mirror::sync` only moves a branch forward, on either side. If the other side has commits of its own,
nothing is pushed over them. They are fetched, and the answer is `Ahead` when they can simply be taken in
or `Apart` when they have to be merged first.

```rust,no_run
use psys_git_sync::{checkout::Checkout, journal::Journal, mirror::{self, Standing}};
use std::path::Path;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let here = Checkout::open(Path::new("log.git"), "outside")?;
let mut journal = Journal::open(Path::new("outward.jsonl"))?;
let ours = here.head()?;
match mirror::sync(&here, &mut journal, "github.com/harbor/log", "main", Some(&ours))? {
    Standing::Same(_) | Standing::Sent { .. } => println!("in step"),
    Standing::Ahead(theirs) => println!("take in {theirs}"),
    Standing::Apart { theirs, .. } => println!("merge {theirs}, then sync again"),
    Standing::Refused(why) => println!("not sent: {why}"),
    Standing::Unknown(why) => println!("sync again to find out: {why}"),
}
# Ok(()) }
```

## When an answer is lost

The journal holds each act before it is sent ([0004](../../docs/decisions/0004-check-before-retry.md)). One
without an ending has an unknown outcome. The next `sync` or `GitHub::offer` asks the host what happened
before it sends anything else. A pull request that was closed while its answer was lost still
counts as opened. Recovery returns its number. Only a new offer after recovery can create another.
Each new offer carries a random identifier in an HTML comment in the pull request body.
This lets recovery find the original even after another request uses the same branch and commit.
If the identifier is missing or was edited out, the act stays open. Once the host confirms that no request
was created, the caller can record `Ending::DidNotHappen` with `Journal::end`.

A confirmed push with a failed journal write returns `MirrorError::Sent` with the commit.
An unconfirmed push returns `Standing::Unknown`. After a write error, reopen the journal before
syncing again. Reopening discards an incomplete final line. Keep the file outside backups.
A restored database must not forget what already went out.

## Push and merge

`Checkout` runs Git in a job's folder with the settings, hooks and credentials Git has there, as Git LFS
needs. For work you do not trust, unpack its parcel first, which carries no hooks and no settings. `push`
replaces only the commit the caller last saw. When a push ends without an answer, it reads the branch on the
server and reports `Unknown` if that settles nothing. Look before pushing again.

`landing::land` merges only if every required check passed on the exact commit named. A success on an earlier
commit does not count, and a check that is still running is `Pending`, not failed. It always makes a merge
commit, never a squash, and returns a receipt with the merged commit. Work that reached the base without a
merge gets none. Implement `Host` for another service. `GitHub` and the plain-Git `Branches` are included.

## Verification

`cargo test --locked -p psys-git-sync` uses real repositories and a local server that answers as GitHub
documents. Nothing leaves the computer.
