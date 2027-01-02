<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Hub and workers

`psys-fleet` is the core of **Phoebe**, the module that joins computers. It lets a product use several of them. One **hub** decides who holds
which job. Each **worker** opens the connection to the hub, takes one job at a
time per slot and hands back results ([0011](../../docs/decisions/0011-one-hub-many-workers.md)).
Any core can use it. Its only Psyche dependency is the
[product contract](../contract/README.md#rehearse-a-replacement) for checking worker versions.
[Psyche Core](../../apps/psyche-core/README.md#work-on-several-computers) offers it as
`psyche fleet` and `psyche worker`. The [second core](../second-core/tests/outpost.rs)
attaches a worker without Psyche Core.

The network protocol is an alpha, as its path `/fleet/unstable-1/` says. Update the hub
and its workers together. The hub checks a remote worker's version both when a job
names it and when it asks for work. The worker reports its running version on every poll.
An unknown or incompatible build can still return results and confirm stops, but gets no
new work. The hub's own machine needs no version exchange.

`Policy::default()` selects the app, core and worker built and tested in this release.
A product that replaces one sets `Policy::tested` to the result of its own
[rehearsal](../contract/README.md#rehearse-a-replacement).

## Assemble it

```rust,no_run
use psys_fleet::{
    http::{HttpLink, serve},
    hub::Hub, key::Token, process::Processes, records::*, spool::Spool,
    sqlite::SqliteLedger, tls::Certificate, worker::{Pace, Worker, join},
};
use std::{path::Path, sync::Arc};

# async fn on_the_hub() -> Result<(), Box<dyn std::error::Error>> {
// On the hub.
let ledger = SqliteLedger::open(Path::new("hub.db"))?;
let hub = Arc::new(Hub::new(Arc::new(ledger), Policy::default()));
hub.wake().await?; // before a worker can reach it
let sweeping = hub.clone();
tokio::spawn(async move { sweeping.tend().await });
let listener = tokio::net::TcpListener::bind("192.168.1.10:7433").await?;
let certificate = Certificate::open(Path::new("hub.key"))?;
let token = hub.invite(None, Labels::new(), 15).await?; // fifteen minutes
let token = token.with_pin(certificate.pin());
let serving = hub.clone();
tokio::spawn(async move {
    serve(listener, serving, &certificate, std::future::pending()).await
});
println!("{}", token.reveal());
hub.assign(NewJob {
    id: "build-1".into(),
    payload: serde_json::json!({ "argv": ["make", "all"] }),
    needs: Labels::new(),
    node: None,
    outward: false,
}).await?;
# Ok(()) }

# async fn on_a_worker(token: &str) -> Result<(), Box<dyn std::error::Error>> {
// On a worker.
let spool = Spool::open(Path::new("worker"))?;
let hub = "https://192.168.1.10:7433";
let token = Token::parse(token).ok_or("not a token")?;
let link = HttpLink::new(hub, token.pin.as_ref())?;
join(&spool, &link, hub, &token, "builder").await?; // only once
let (_quit, asked) = tokio::sync::watch::channel(false);
let runner = Arc::new(Processes::default());
Worker::new(spool, Arc::new(link), runner, 2, Pace::default()).work(asked).await?;
# Ok(()) }
```

To let the hub's own machine work too, call `Hub::join_here` with a spool and pass
the hub itself as the worker's link. That needs no token and no network.

| Module | Use |
| --- | --- |
| [`ledger`](src/ledger.rs) | Every rule, as one function `apply` over an open transaction. `Ledger` is the store |
| [`hub`](src/hub.rs) | The owner's commands, waiting polls, and receipts for the host |
| [`sqlite`](src/sqlite.rs) | The ledger in one file. PostgreSQL is in [`psys-fleet-pg`](../fleet-pg/README.md) |
| [`http`](src/http.rs) | The hub's five routes and the worker's link to them |
| [`tls`](src/tls.rs) | The certificate that the hub makes for itself |
| [`tunnel`](src/tunnel.rs) | A local address through which a program on a worker reaches the hub |
| [`worker`](src/worker.rs) | The worker's loop and `Runner`, which the product writes |
| [`spool`](src/spool.rs) | What a worker keeps on disk: its key, the jobs it holds and undelivered reports |
| [`process`](src/process.rs) | A `Runner` for programs. It ends their descendants too |

Without the default feature `full`, only the records, keys and rules are built. `psyche-system`
offers that as `fleet-ledger`.

## Who takes part

Only a computer that joined with an invitation, plus the hub's own machine. Psyche does not guess
whether a machine is a server. A token works once and ends after the time you
gave it. The worker makes its own key, and the hub keeps only the SHA-256 digest
of the token and the key.

`NodeChange::Rotate` asks a worker for a new key. Work goes on meanwhile. The old key ends with
the first use of the new one, or after `Policy::key_grace` (ten minutes).
`NodeChange::Revoke` takes effect with the next request. The hub then takes the
node's jobs back, and the worker ends what it still runs.

A machine belongs to one hub per folder. When it joins another one, it ends what the first hub gave
it and never sends that hub's results to the new one. Let it finish before you move it. A refused token leaves the present membership as it is.

The connection uses TLS. The hub makes its own certificate, the token carries the digest of it,
and the worker accepts no other one, except for a certificate that a public authority gave to that
address. So nobody in between can read a key or give out work. Keep the certificate's file: with a
new one, every worker has to join again. `HttpLink::new` takes plain `http` only for this same
computer. A hub that uses `router` in a server of its own brings its own TLS.

Keep the hub on a private network such as a LAN or Tailscale all the same. A worker runs what its
hub sends, so join only a hub you trust.

## One holder for each job

Each time a job is handed out its `epoch` rises. This number is the fencing
token, and a result counts only with the current one. Pass it on to any system that can
refuse an older number.

A worker renews its lease with each poll. After `lease` and `grace` (90 seconds in
all) without a word, the job moves to another worker. If the first one comes back
later, its result goes to `Job::late` and is marked `Stale`. It never becomes the job's result.
While the hub is away, a worker finishes what it holds, keeps the reports on disk and sends
them again until the hub answers. A report that arrives twice is counted once.

**A job must be safe to repeat, or say that it is not.** Set `NewJob::outward` for a job
that is itself an act outside, such as a deploy. For a single act within a job, call `Task::begin`
before it and `Task::acted` after it. Only a retry within that call reuses its grant.
A concurrent call for the same act gets no second grant. The hub records the act before it starts
([0004](../../docs/decisions/0004-check-before-retry.md)). Such a job shows `needs_decision`
instead of moving, and waits for `Hub::decide`. So does a job that was handed out
`Policy::tries` times without an end.

`NewJob::node` names the only computer that may take a job. If you revoke that one, the job shows
`needs_node`, and the hub refuses a new job for it. `Hub::reassign` names another node, or lets any
fitting one take the job. It works for every job that nobody holds.

## Offer more at the same address

A host can merge routes of its own into `router` and serve both with `http::serve_app`. Workers
then need no second address and no second invitation. Psyche Core answers the
[model calls](../model-relay/README.md#serve-the-jobs-of-a-hub) of its jobs that way.

`Task::pass` gives a run a word to show there. The worker makes it from its own key, and the hub
stores nothing. `Hub::bearer` returns the job it belongs to. Ask again for each request. A pass is
refused once its run has ended or moved, the job was asked to stop, or the worker was removed or
has a new key. It cannot take jobs or report for the worker. `Peer` tells where a request comes from.

A program does not know the hub's certificate. `Tunnel` opens an address on the worker, for this
computer alone, and accepts only the pinned hub at the other end. It adds no key.

## Stopping

`Hub::stop` sets `stopping`. The job becomes `stopped` when every worker that ever held it
has confirmed that nothing of it is left, including an earlier holder that lost its lease. If a
machine never comes back, look at it yourself and use `Decision::Ended`, or give up with
`Decision::Abandon`, which claims nothing. A result that arrives while such an earlier holder is
unconfirmed goes to `Job::late` and does not end the stop. You can also stop a job that has its
result while an earlier holder is unconfirmed. It shows `stopping` until that one has ended, and
keeps its result.

On Linux, `Processes` finds descendants through a mark in their environment. That
covers a double fork, a new session and a worker that was killed. On other systems it knows
the process group and its descendants, so a program that leaves its group can outlive a
stop. Neither holds hostile code. Use a sandbox for that.

If such a worker is killed right after it started a program, it may not know which process that was.
No machine can settle this, so the worker writes the run down as unconfirmed and keeps its slot, and the job
shows `needs_check`. Look at that computer, end what is left, and then decide `Decision::Ended` at the
hub or call [`spool::check`](src/spool.rs) there. The worker drops the run and takes work again. It
also ends normally while a run is unconfirmed, and looks again at its next start.

## Keep the host's journal in step

A host often records an assignment or a result in a journal of its own. A crash between the
two writes must not leave them apart. Every transition makes one `Receipt` with a permanent ID,
and there are three ways to take it over:

| The host's journal is | Use | Guarantee |
| --- | --- | --- |
| In the same PostgreSQL database | `psys_fleet_pg::FleetLedger::with_journal` | Every transition commits with the host's record, or neither does |
| In a transaction the host has open | `psys_fleet_pg::apply_in` | The assignment commits with the host's own change, or neither does |
| Anywhere else | `Hub::deliver` with an `Inbox` | Each receipt arrives at least once. The host records `Receipt::id` with its change and ignores a known ID |

`Hub::assign` is idempotent by the job's ID, so a host may repeat it after an unknown outcome. The same ID
with other work is refused, also after `Command::Forget` dropped the job. Receipts wait in the ledger until the host takes them. A host that
wants none still has to call `deliver` with an inbox that accepts everything, or they pile up.

## Limits

- There is one hub. While it is away nothing new starts.
- Records are not part of `psyche backup`. After a restore the hub starts empty and the
  computers join again, because an old copy could give out a fencing number twice.
- This crate does not choose by load. A host can feed the reports of its workers to the
  [roster](../contract/README.md#place-jobs-on-several-computers) and name the computer in
  `NewJob::node`. [Job slots](../kit/README.md#a-place-for-each-job) and
  [moving a job](../storage/README.md#move-a-job-to-another-computer) are parts of their own.
  `psyche worker` does not use any of the three yet.

```sh
cargo test --locked -p psys-fleet
```

[`rules.rs`](tests/rules.rs) checks the decisions with a clock it can move.
[`machines.rs`](tests/machines.rs) uses real sockets, programs and a worker process that gets killed.
