// SPDX-License-Identifier: AGPL-3.0-only
//! What the ledger allows, with a clock that the test moves.
use psys_fleet::{
    Applied, BoxFuture, Change, Error, Ledger, Refusal,
    hub::{Hub, Inbox},
    key::{Digest, Secret},
    records::*,
    sqlite::SqliteLedger,
};
use serde_json::json;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
};

struct Bench {
    hub: Hub,
    time: Arc<AtomicU64>,
    _dir: tempfile::TempDir,
}

struct Machine(Proof);

fn refused<T: std::fmt::Debug>(result: Result<T, Error>) -> Refusal {
    match result {
        Err(Error::Refused(refusal)) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn job(id: &str) -> NewJob {
    NewJob {
        id: id.into(),
        payload: json!({"do": id}),
        needs: Labels::new(),
        node: None,
        outward: false,
    }
}

fn labels(list: &[(&str, &str)]) -> Labels {
    let list = list.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    list.collect()
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let time = Arc::new(AtomicU64::new(1_000_000));
        let now = time.clone();
        let ledger = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
        let hub = Hub::new(Arc::new(ledger), Policy::default())
            .with_clock(Arc::new(move || now.load(SeqCst)));
        Self {
            hub,
            time,
            _dir: dir,
        }
    }

    fn pass(&self, ms: u64) {
        self.time.fetch_add(ms, SeqCst);
    }

    /// Longer than a lease with its grace.
    fn lapse(&self) {
        self.pass(Policy::default().lease + Policy::default().grace);
    }

    async fn enroll(&self, invite: &str, secret: &Secret, key: &Digest) -> Result<Reply, Error> {
        let enroll = Enroll {
            invite: invite.into(),
            secret: secret.clone(),
            key: key.clone(),
            name: "box".into(),
            facts: psys_fleet::hub::facts(),
        };
        let node = psys_fleet::key::fresh_id("node").unwrap();
        self.hub.command(Command::Enroll { node, enroll }).await
    }

    async fn machine(&self, has: &[(&str, &str)]) -> Machine {
        let token = self.hub.invite(None, labels(has), 10).await.unwrap();
        let key = Secret::fresh().unwrap().digest();
        let joined = self.enroll(&token.invite, &token.secret, &key).await;
        let Ok(Reply::Node(node)) = joined else {
            panic!("{joined:?}")
        };
        Machine(Proof { node: node.id, key })
    }

    async fn poll(
        &self,
        who: &Machine,
        held: &[(&str, u64)],
        room: usize,
    ) -> Result<Orders, Error> {
        self.poll_as(who, held, room, Some(env!("CARGO_PKG_VERSION")))
            .await
    }

    async fn poll_as(
        &self,
        who: &Machine,
        held: &[(&str, u64)],
        room: usize,
        version: Option<&str>,
    ) -> Result<Orders, Error> {
        let held = held.iter().map(|(job, epoch)| Held {
            job: job.to_string(),
            epoch: *epoch,
            ending: false,
            unconfirmed: None,
        });
        let poll = Poll {
            version: version.map(str::to_owned),
            held: held.collect(),
            room,
            wait: 0,
        };
        let by = who.0.clone();
        let first = true;
        match self.hub.command(Command::Poll { by, poll, first }).await? {
            Reply::Orders(orders) => Ok(orders),
            other => panic!("{other:?}"),
        }
    }

    /// Take the one job that is waiting and return its epoch.
    async fn take(&self, who: &Machine) -> u64 {
        let orders = self.poll(who, &[], 1).await.unwrap();
        assert_eq!(orders.offers.len(), 1, "{orders:?}");
        orders.offers[0].epoch
    }

    async fn report(
        &self,
        who: &Machine,
        job: &str,
        epoch: u64,
        n: u64,
        body: Body,
    ) -> Result<Ack, Error> {
        let report = Report {
            job: job.into(),
            epoch,
            n,
            body,
        };
        let by = who.0.clone();
        let reports = vec![report];
        match self.hub.command(Command::Report { by, reports }).await? {
            Reply::Acks(acks) => Ok(acks[0]),
            other => panic!("{other:?}"),
        }
    }

    async fn begin(&self, who: &Machine, job: &str, epoch: u64, act: &str) -> Result<Reply, Error> {
        self.hub
            .command(Command::Begin {
                by: who.0.clone(),
                job: job.into(),
                epoch,
                act: act.into(),
                attempt: psys_fleet::key::fresh_id("act").unwrap(),
            })
            .await
    }

    async fn shown(&self, job: &str) -> Shown {
        self.hub.job(job).await.unwrap().shown(self.hub.policy())
    }

    async fn events(&self) -> Vec<Receipt> {
        let command = Command::Receipts { limit: 1000 };
        match self.hub.command(command).await.unwrap() {
            Reply::Receipts(receipts) => receipts,
            other => panic!("{other:?}"),
        }
    }
}

fn done(result: &str) -> Body {
    Body::Finished {
        ok: true,
        result: json!(result),
    }
}

fn ended() -> Body {
    Body::Terminated {
        exit: Exit::note("killed"),
    }
}

#[tokio::test]
async fn an_untested_worker_gets_neither_named_nor_queued_work() {
    for version in [
        None,
        Some("not-a-version"),
        Some("0.0.0"),
        Some("0.0.1-alpha.1+other"),
    ] {
        let bench = Bench::new();
        let token = bench.hub.invite(None, Labels::new(), 10).await.unwrap();
        let key = Secret::fresh().unwrap().digest();
        let mut facts = Labels::new();
        if let Some(version) = version {
            facts.insert("version".into(), version.into());
        }
        let enroll = Enroll {
            invite: token.invite,
            secret: token.secret,
            key: key.clone(),
            name: "old".into(),
            facts,
        };
        let node = "remote".to_string();
        bench
            .hub
            .command(Command::Enroll {
                node: node.clone(),
                enroll,
            })
            .await
            .unwrap();
        let worker = Machine(Proof {
            node: node.clone(),
            key,
        });
        let mut pinned = job("pinned");
        pinned.node = Some(node);
        assert_eq!(refused(bench.hub.assign(pinned).await), Refusal::Untested);
        assert!(bench.events().await.is_empty());
        bench.hub.assign(job("queued")).await.unwrap();
        assert!(
            bench
                .poll_as(&worker, &[], 1, version)
                .await
                .unwrap()
                .offers
                .is_empty()
        );
        let current = bench.machine(&[]).await;
        assert_eq!(bench.take(&current).await, 1);
    }
}

#[tokio::test]
async fn a_reconnected_older_worker_can_finish_but_gets_no_more_offers() {
    let bench = Bench::new();
    let worker = bench.machine(&[]).await;
    let pinned = |id| NewJob {
        node: Some(worker.0.node.clone()),
        ..job(id)
    };
    bench.hub.assign(pinned("old")).await.unwrap();
    let epoch = bench.take(&worker).await;
    bench.hub.assign(pinned("next")).await.unwrap();
    let poll = bench.poll_as(&worker, &[], 2, None).await.unwrap();
    assert!(poll.offers.is_empty(), "no redelivery or new lease");
    assert_eq!(
        refused(bench.hub.assign(pinned("later")).await),
        Refusal::Untested
    );
    bench.hub.stop("old").await.unwrap();
    let poll = bench
        .poll_as(&worker, &[("old", epoch)], 1, Some("0.0.0"))
        .await
        .unwrap();
    assert_eq!(poll.stops, [("old".into(), epoch)]);
    assert!(poll.offers.is_empty());
    bench
        .report(&worker, "old", epoch, 1, ended())
        .await
        .unwrap();
    assert_eq!(bench.shown("old").await, Shown::Stopped);
    assert_eq!(bench.take(&worker).await, 1);
}

#[tokio::test]
async fn an_invitation_admits_one_machine_once_and_in_time() {
    let bench = Bench::new();
    let token = bench.hub.invite(None, Labels::new(), 10).await.unwrap();
    let key = Secret::fresh().unwrap().digest();
    let wrong = Secret::fresh().unwrap();
    assert_eq!(
        refused(bench.enroll(&token.invite, &wrong, &key).await),
        Refusal::Invite
    );
    let first = bench.enroll(&token.invite, &token.secret, &key).await;
    // The answer got lost and the machine asks again with the same key.
    let again = bench.enroll(&token.invite, &token.secret, &key).await;
    assert_eq!(first, again);
    assert!(first.is_ok());
    let other = Secret::fresh().unwrap().digest();
    assert_eq!(
        refused(bench.enroll(&token.invite, &token.secret, &other).await),
        Refusal::Invite
    );
    assert_eq!(bench.hub.nodes().await.unwrap().len(), 1);

    let late = bench.hub.invite(None, Labels::new(), 10).await.unwrap();
    bench.pass(10 * 60_000);
    assert_eq!(
        refused(bench.enroll(&late.invite, &late.secret, &key).await),
        Refusal::Invite
    );
}

#[tokio::test]
async fn an_old_key_ends_with_its_grace_or_with_the_first_use_of_the_new_one() {
    for used in [false, true] {
        let bench = Bench::new();
        let old = bench.machine(&[]).await;
        let new = Machine(Proof {
            node: old.0.node.clone(),
            key: Secret::fresh().unwrap().digest(),
        });
        let rotate = Command::Rotate {
            by: old.0.clone(),
            key: new.0.key.clone(),
        };
        bench.hub.command(rotate.clone()).await.unwrap();
        // The answer got lost, so the machine still shows the old key.
        bench.hub.command(rotate).await.unwrap();
        // It may finish work, but whoever has it cannot take the machine over.
        let other = Command::Rotate {
            by: old.0.clone(),
            key: Secret::fresh().unwrap().digest(),
        };
        assert_eq!(refused(bench.hub.command(other).await), Refusal::Key);
        bench.poll(&old, &[], 0).await.unwrap();
        if used {
            bench.poll(&new, &[], 0).await.unwrap();
        } else {
            bench.pass(Policy::default().key_grace);
        }
        assert_eq!(refused(bench.poll(&old, &[], 0).await), Refusal::Key);
        bench.poll(&new, &[], 0).await.unwrap();
    }
}

#[tokio::test]
async fn a_removed_machine_loses_its_job_at_once_and_is_never_heard_again() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    let epoch = bench.take(&a).await;
    bench
        .hub
        .change(&a.0.node, NodeChange::Revoke)
        .await
        .unwrap();
    assert_eq!(bench.shown("build").await, Shown::Moving);
    let late = bench.report(&a, "build", epoch, 1, done("old")).await;
    assert_eq!(refused(late), Refusal::Revoked);
    assert_eq!(refused(bench.poll(&a, &[], 1).await), Refusal::Revoked);
    assert_eq!(bench.take(&b).await, epoch + 1);
}

#[tokio::test]
async fn a_job_for_a_removed_machine_waits_for_another_choice() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    let pinned = |id: &str| NewJob {
        node: Some(a.0.node.clone()),
        ..job(id)
    };
    let (held, mut act) = (pinned("held"), pinned("act"));
    act.outward = true;
    for work in [held.clone(), act, pinned("queued")] {
        bench.hub.assign(work).await.unwrap();
    }
    let orders = bench.poll(&a, &[], 2).await.unwrap();
    assert_eq!(orders.offers.len(), 2);
    let revoke = NodeChange::Revoke;
    bench.hub.change(&a.0.node, revoke).await.unwrap();

    // Nothing says that a job is moving while nobody may take it.
    assert_eq!(bench.shown("held").await, Shown::NeedsNode);
    assert_eq!(bench.shown("queued").await, Shown::NeedsNode);
    assert_eq!(bench.shown("act").await, Shown::NeedsDecision);
    bench.hub.decide("act", Decision::Retry).await.unwrap();
    assert_eq!(bench.shown("act").await, Shown::NeedsNode);
    assert!(bench.poll(&b, &[], 3).await.unwrap().is_empty());

    let gone = || Some(a.0.node.clone());
    let new = bench.hub.assign(pinned("new")).await;
    assert_eq!(refused(new), Refusal::Revoked);
    let same = bench.hub.reassign("held", gone()).await;
    assert_eq!(refused(same), Refusal::Revoked);
    let nobody = bench.hub.reassign("held", Some("nobody".into())).await;
    assert_eq!(refused(nobody), Refusal::NoSuchNode);

    let next = Some(b.0.node.clone());
    bench.hub.reassign("held", next.clone()).await.unwrap();
    bench.hub.reassign("act", None).await.unwrap();
    assert_eq!(bench.shown("held").await, Shown::Moving);
    assert_eq!(bench.shown("act").await, Shown::Queued);
    let events = bench.events().await.len();
    // The same choice again, and the host's first order again, change nothing.
    bench.hub.reassign("held", next.clone()).await.unwrap();
    bench.hub.assign(held).await.unwrap();
    assert_eq!(bench.events().await.len(), events);
    let orders = bench.poll(&b, &[], 3).await.unwrap();
    let taken = orders.offers.iter().map(|o| (o.job.as_str(), o.epoch));
    assert_eq!(taken.collect::<Vec<_>>(), [("held", 2), ("act", 2)]);
    // Nobody takes a job out of the hands of its holder.
    assert_eq!(
        refused(bench.hub.reassign("held", None).await),
        Refusal::State
    );
}

#[tokio::test]
async fn a_hub_that_starts_finds_jobs_an_earlier_version_left_to_a_removed_machine() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    let mut work = job("build");
    work.node = Some(a.0.node.clone());
    bench.hub.assign(work).await.unwrap();
    bench
        .hub
        .change(&a.0.node, NodeChange::Revoke)
        .await
        .unwrap();
    let file = rusqlite::Connection::open(bench._dir.path().join("hub.db")).unwrap();
    let forget = "UPDATE records SET body=json_remove(body,'$.stranded') WHERE kind='job'";
    assert_eq!(file.execute(forget, []).unwrap(), 1);
    assert_eq!(bench.shown("build").await, Shown::Queued);
    bench.hub.wake().await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::NeedsNode);
}

#[tokio::test]
async fn a_person_settles_a_run_that_its_worker_cannot() {
    for stopping in [false, true] {
        let bench = Bench::new();
        let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
        bench.hub.assign(job("build")).await.unwrap();
        let epoch = bench.take(&a).await;
        let ask = async |unconfirmed: Option<&str>| {
            let held = Held {
                job: "build".into(),
                epoch,
                ending: true,
                unconfirmed: unconfirmed.map(str::to_owned),
            };
            let poll = Poll {
                version: Some(env!("CARGO_PKG_VERSION").into()),
                held: vec![held],
                room: 0,
                wait: 0,
            };
            let (by, first) = (a.0.clone(), true);
            match bench.hub.command(Command::Poll { by, poll, first }).await {
                Ok(Reply::Orders(orders)) => orders,
                other => panic!("{other:?}"),
            }
        };
        assert!(ask(None).await.is_empty());
        // Without a doubt the run is at work, and no decision cuts in.
        let early = bench.hub.decide("build", Decision::Ended).await;
        assert_eq!(refused(early), Refusal::State);

        assert!(ask(Some("no number")).await.is_empty());
        let shown = bench.hub.job("build").await.unwrap();
        assert_eq!(shown.runs[&epoch].unconfirmed.as_deref(), Some("no number"));
        assert_eq!(bench.shown("build").await, Shown::NeedsCheck);
        if stopping {
            bench.hub.stop("build").await.unwrap();
            assert_eq!(bench.shown("build").await, Shown::Stopping);
        }
        bench.hub.decide("build", Decision::Ended).await.unwrap();
        // The worker hears of it until it has written it down.
        for _ in 0..2 {
            let ended = ask(Some("no number")).await.ended;
            assert_eq!(ended, [("build".into(), epoch)]);
        }
        assert!(ask(None).await.is_empty());
        let report = bench.report(&a, "build", epoch, 1, ended()).await;
        assert_eq!(report, Ok(Ack::Stale));
        if stopping {
            assert_eq!(bench.shown("build").await, Shown::Stopped);
        } else {
            assert_eq!(bench.take(&b).await, epoch + 1);
        }
    }
}

#[tokio::test]
async fn a_check_of_an_earlier_machine_leaves_the_present_holder_alone() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    let held = Held {
        job: "build".into(),
        epoch: old,
        ending: true,
        unconfirmed: Some("no number".into()),
    };
    let poll = Poll {
        version: None,
        held: vec![held],
        room: 0,
        wait: 0,
    };
    let (by, first) = (a.0.clone(), true);
    let ask = Command::Poll { by, poll, first };
    bench.hub.command(ask.clone()).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Running);
    bench.hub.decide("build", Decision::Ended).await.unwrap();
    let Reply::Orders(orders) = bench.hub.command(ask).await.unwrap() else {
        panic!("no orders")
    };
    assert_eq!(orders.ended, [("build".into(), old)]);
    let committed = bench.report(&b, "build", new, 1, done("new")).await;
    assert_eq!(committed, Ok(Ack::Committed));
    assert_eq!(bench.shown("build").await, Shown::Succeeded);
}

#[tokio::test]
async fn a_check_speaks_only_of_the_machine_that_asked_for_it() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    let held = Held {
        job: "build".into(),
        epoch: new,
        ending: true,
        unconfirmed: Some("no number".into()),
    };
    let poll = Poll {
        version: None,
        held: vec![held],
        room: 0,
        wait: 0,
    };
    let (by, first) = (b.0.clone(), true);
    let ask = Command::Poll { by, poll, first };
    bench.hub.command(ask).await.unwrap();
    let job = bench.hub.decide("build", Decision::Ended).await.unwrap();
    // Nobody looked at the first machine, which may still be at work.
    assert!(!job.runs[&old].ended && job.runs[&new].ended);
    bench.hub.stop("build").await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopping);
    bench.report(&a, "build", old, 1, ended()).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopped);
}

#[tokio::test]
async fn work_goes_only_to_designated_open_machines_with_the_right_labels() {
    let bench = Bench::new();
    let plain = bench.machine(&[]).await;
    let gpu = bench.machine(&[("gpu", "yes")]).await;
    let mut work = job("train");
    work.needs = labels(&[("gpu", "yes")]);
    bench.hub.assign(work).await.unwrap();
    assert!(bench.poll(&plain, &[], 1).await.unwrap().is_empty());
    for (close, open) in [
        (NodeChange::Enabled(false), NodeChange::Enabled(true)),
        (NodeChange::Draining(true), NodeChange::Draining(false)),
    ] {
        bench.hub.change(&gpu.0.node, close).await.unwrap();
        assert!(bench.poll(&gpu, &[], 1).await.unwrap().is_empty());
        bench.hub.change(&gpu.0.node, open).await.unwrap();
    }
    assert_eq!(bench.take(&gpu).await, 1);

    let mut only = job("here");
    only.node = Some(plain.0.node.clone());
    bench.hub.assign(only).await.unwrap();
    assert!(
        bench
            .poll(&gpu, &[("train", 1)], 1)
            .await
            .unwrap()
            .is_empty()
    );
    bench.take(&plain).await;
}

#[tokio::test]
async fn a_moved_job_takes_only_the_new_holders_result() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    assert_eq!(new, old + 1);

    // The first holder comes back. It is told to end, and its result is kept
    // beside the job without touching it.
    let orders = bench.poll(&a, &[("build", old)], 1).await.unwrap();
    assert_eq!(orders.stops, [("build".to_owned(), old)]);
    let ack = bench.report(&a, "build", old, 1, done("old")).await;
    assert_eq!(ack, Ok(Ack::Stale));
    assert_eq!(bench.shown("build").await, Shown::Running);

    let ack = bench.report(&b, "build", new, 1, done("new")).await;
    assert_eq!(ack, Ok(Ack::Committed));
    // The new number does not help a machine that never got it.
    let ack = bench.report(&a, "build", new, 2, done("forged")).await;
    assert_eq!(ack, Ok(Ack::Stale));
    let job = bench.hub.job("build").await.unwrap();
    assert_eq!(job.phase, Phase::Succeeded);
    assert_eq!(job.result, Some(json!("new")));
    assert_eq!(job.late.len(), 1);
    assert_eq!(
        (job.late[0].epoch, &job.late[0].result),
        (old, &json!("old"))
    );
}

#[tokio::test]
async fn a_holder_that_returns_before_anybody_took_over_goes_on() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    bench.hub.assign(job("build")).await.unwrap();
    let epoch = bench.take(&a).await;
    bench.lapse();
    bench.hub.command(Command::Sweep).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Moving);
    let orders = bench.poll(&a, &[("build", epoch)], 1).await.unwrap();
    assert!(orders.is_empty(), "{orders:?}");
    assert_eq!(bench.shown("build").await, Shown::Running);
    let ack = bench.report(&a, "build", epoch, 1, done("ok")).await;
    assert_eq!(ack, Ok(Ack::Committed));
}

#[tokio::test]
async fn polls_keep_a_lease_and_a_hub_that_was_away_gives_a_new_one() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("long")).await.unwrap();
    let epoch = bench.take(&a).await;
    for _ in 0..10 {
        bench.pass(50_000);
        bench.poll(&a, &[("long", epoch)], 0).await.unwrap();
        assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
    }
    // The hub was off for an hour. Nobody could renew.
    bench.pass(3_600_000);
    bench.hub.wake().await.unwrap();
    assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
    bench.lapse();
    assert_eq!(bench.take(&b).await, epoch + 1);
}

#[tokio::test]
async fn a_hub_that_slept_does_not_start_a_running_job_again() {
    let mut bench = Bench::new();
    bench.hub = bench.hub.noticing_pauses();
    let (worker, other) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("long")).await.unwrap();
    let epoch = bench.take(&worker).await;

    // Whoever asks first after the computer wakes, a sweep or another worker.
    for _ in 0..2 {
        bench.lapse();
        bench.hub.command(Command::Sweep).await.unwrap();
        let orders = bench.poll(&other, &[], 1).await.unwrap();
        assert!(orders.offers.is_empty(), "started it twice: {orders:?}");
        bench.lapse();
        let orders = bench.poll(&other, &[], 1).await.unwrap();
        assert!(orders.offers.is_empty(), "started it twice: {orders:?}");
        let orders = bench.poll(&worker, &[("long", epoch)], 1).await.unwrap();
        assert!(orders.stops.is_empty(), "ended the first run: {orders:?}");
    }
    assert_eq!(bench.shown("long").await, Shown::Running);

    // Silence while the hub is there still ends the lease.
    for _ in 0..10 {
        bench.pass(10_000);
        bench.hub.command(Command::Sweep).await.unwrap();
    }
    assert!(bench.take(&other).await > epoch);
}

#[tokio::test(start_paused = true)]
async fn an_idle_hub_with_a_short_lease_does_not_take_its_own_rounds_for_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
    let begun = tokio::time::Instant::now();
    let clock = move || 1_000_000 + begun.elapsed().as_millis() as u64;
    let policy = Policy {
        lease: 10_000,
        ..Policy::default()
    };
    let hub = Hub::new(Arc::new(ledger), policy);
    let bench = Bench {
        hub: hub.with_clock(Arc::new(clock)).noticing_pauses(),
        time: Arc::default(),
        _dir: dir,
    };
    let worker = bench.machine(&[]).await;
    bench.hub.assign(job("left")).await.unwrap();
    bench.take(&worker).await;
    // Nobody but the hub itself is there.
    let silence = std::time::Duration::from_secs(60);
    let tended = tokio::time::timeout(silence, bench.hub.tend()).await;
    assert!(tended.is_err());
    assert_ne!(bench.shown("left").await, Shown::Running);
}

#[tokio::test]
async fn an_answer_that_got_lost_is_sent_again_with_the_same_number() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    let mut work = job("build");
    work.outward = true;
    bench.hub.assign(work).await.unwrap();
    let first = bench.take(&a).await;
    assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
    assert_eq!(bench.take(&a).await, first);
    // Even after a lapse. The machine is the only one that can know that the
    // work never started, so work outside needs no decision either.
    bench.lapse();
    assert_eq!(bench.take(&a).await, first);
    assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
    // Once the machine knows of it, it is not offered again.
    let orders = bench.poll(&a, &[("build", first)], 1).await.unwrap();
    assert!(orders.is_empty());
}

#[tokio::test]
async fn a_repeated_report_counts_once() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    bench.hub.assign(job("build")).await.unwrap();
    let epoch = bench.take(&a).await;
    let step = Body::Progress(json!("half"));
    for (n, body, expected) in [
        (1, step.clone(), Ack::Committed),
        (1, step, Ack::Repeated),
        (2, done("ok"), Ack::Committed),
        (2, done("ok"), Ack::Repeated),
    ] {
        let ack = bench.report(&a, "build", epoch, n, body).await;
        assert_eq!(ack, Ok(expected));
    }
    let events = bench.events().await;
    let ids: BTreeSet<_> = events.iter().map(|r| r.id.clone()).collect();
    assert_eq!(ids.len(), events.len());
    let count = |wanted: fn(&Event) -> bool| events.iter().filter(|r| wanted(&r.event)).count();
    assert_eq!(count(|e| matches!(e, Event::Progress { .. })), 1);
    assert_eq!(count(|e| matches!(e, Event::Finished { .. })), 1);
}

#[tokio::test]
async fn a_stop_is_complete_only_when_every_run_has_ended() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    // Nothing ever ran, so nothing can be left.
    bench.hub.assign(job("waiting")).await.unwrap();
    bench.hub.stop("waiting").await.unwrap();
    assert_eq!(bench.shown("waiting").await, Shown::Stopped);

    bench.hub.assign(job("build")).await.unwrap();
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    bench.hub.stop("build").await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopping);
    let orders = bench.poll(&b, &[("build", new)], 1).await.unwrap();
    assert_eq!(orders.stops, [("build".to_owned(), new)]);

    // Silence is not an end, however long it lasts.
    bench.report(&b, "build", new, 1, ended()).await.unwrap();
    bench.lapse();
    bench.lapse();
    bench.hub.command(Command::Sweep).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopping);
    // The first holder was cut off and may still be at work until it says so.
    let ack = bench.report(&a, "build", old, 1, ended()).await;
    assert_eq!(ack, Ok(Ack::Stale));
    assert_eq!(bench.shown("build").await, Shown::Stopped);
}

#[tokio::test]
async fn a_result_does_not_close_a_stop_while_an_earlier_holder_may_be_at_work() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    bench.hub.stop("build").await.unwrap();
    // It was done before it heard of the stop.
    bench
        .report(&b, "build", new, 1, done("new"))
        .await
        .unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopping);
    let kept = bench.hub.job("build").await.unwrap();
    assert_eq!((kept.result, kept.late.len()), (None, 1));
    bench.report(&a, "build", old, 1, ended()).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopped);

    // With nobody else at work the result counts.
    bench.hub.assign(job("test")).await.unwrap();
    let only = bench.take(&a).await;
    bench.hub.stop("test").await.unwrap();
    bench
        .report(&a, "test", only, 1, done("fine"))
        .await
        .unwrap();
    assert_eq!(bench.shown("test").await, Shown::Succeeded);
}

#[tokio::test]
async fn a_finished_job_can_be_stopped_for_an_earlier_holder() {
    for person in [None, Some(Decision::Ended), Some(Decision::Abandon)] {
        let bench = Bench::new();
        let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
        bench.hub.assign(job("build")).await.unwrap();
        let old = bench.take(&a).await;
        bench.lapse();
        let new = bench.take(&b).await;
        let report = done("new");
        bench.report(&b, "build", new, 1, report).await.unwrap();
        assert_eq!(bench.shown("build").await, Shown::Succeeded);

        bench.hub.stop("build").await.unwrap();
        assert_eq!(bench.shown("build").await, Shown::Stopping);
        assert_eq!(bench.hub.jobs(false).await.unwrap().len(), 1);
        let forget = || Command::Forget {
            job: "build".into(),
        };
        assert_eq!(refused(bench.hub.command(forget()).await), Refusal::State);
        // Nobody gets it again, and the first holder is told.
        assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
        let orders = bench.poll(&a, &[("build", old)], 1).await.unwrap();
        assert_eq!(orders.stops, [("build".to_owned(), old)]);
        let given_up = person == Some(Decision::Abandon);
        if let Some(decision) = person {
            bench.hub.decide("build", decision).await.unwrap();
        } else {
            bench.report(&a, "build", old, 1, ended()).await.unwrap();
        }
        assert_eq!(bench.shown("build").await, Shown::Succeeded);
        let kept = bench.hub.job("build").await.unwrap();
        assert!(kept.result.is_some());
        assert_eq!(kept.loose().count(), usize::from(given_up));
        assert!(bench.hub.jobs(false).await.unwrap().is_empty());
        bench.hub.command(forget()).await.unwrap();
    }
}

#[tokio::test]
async fn a_stop_asks_about_a_run_that_the_worker_did_not_name() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    bench.hub.assign(job("build")).await.unwrap();
    // The answers to both machines got lost.
    let old = bench.take(&a).await;
    bench.lapse();
    let new = bench.take(&b).await;
    bench.hub.stop("build").await.unwrap();
    // One that names the run did get it.
    bench.poll(&b, &[("build", new)], 0).await.unwrap();
    // Silence about it proves nothing, since an old poll can come late.
    for (machine, epoch) in [(&a, old), (&b, new)] {
        let orders = bench.poll(machine, &[], 1).await.unwrap();
        assert!(orders.offers.is_empty());
        assert_eq!(orders.stops, [("build".to_owned(), epoch)]);
        assert_eq!(bench.shown("build").await, Shown::Stopping);
        let ack = bench.report(machine, "build", epoch, 1, ended()).await;
        ack.unwrap();
    }
    assert_eq!(bench.shown("build").await, Shown::Stopped);
}

#[tokio::test]
async fn a_removed_machine_keeps_a_stop_open_until_a_person_has_looked() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    bench.hub.assign(job("build")).await.unwrap();
    bench.take(&a).await;
    bench.hub.stop("build").await.unwrap();
    bench
        .hub
        .change(&a.0.node, NodeChange::Revoke)
        .await
        .unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopping);
    bench.hub.decide("build", Decision::Ended).await.unwrap();
    assert_eq!(bench.shown("build").await, Shown::Stopped);
}

#[tokio::test]
async fn a_begin_retry_survives_a_hub_restart_but_cannot_override_a_stop() {
    let bench = Bench::new();
    let worker = bench.machine(&[]).await;
    bench.hub.assign(job("order")).await.unwrap();
    let epoch = bench.take(&worker).await;
    let begin = |attempt: &str| Command::Begin {
        by: worker.0.clone(),
        job: "order".into(),
        epoch,
        act: "send".into(),
        attempt: attempt.into(),
    };
    bench.hub.command(begin("first")).await.unwrap();
    let saved = bench.hub.job("order").await.unwrap();
    drop(bench.hub);

    let ledger = SqliteLedger::open(&bench._dir.path().join("hub.db")).unwrap();
    let hub = Hub::new(Arc::new(ledger), Policy::default())
        .with_clock(Arc::new(move || bench.time.load(SeqCst)));
    hub.wake().await.unwrap();
    assert_eq!(hub.command(begin("first")).await.unwrap(), Reply::Done);
    assert_eq!(
        refused(hub.command(begin("other")).await),
        Refusal::ActedBefore
    );
    assert_eq!(hub.job("order").await.unwrap(), saved);
    hub.stop("order").await.unwrap();
    assert_eq!(
        refused(hub.command(begin("first")).await),
        Refusal::Stopping
    );
}

#[tokio::test]
async fn an_act_outside_is_never_repeated_without_a_decision() {
    for outcome in [None, Some(true), Some(false)] {
        let bench = Bench::new();
        let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
        bench.hub.assign(job("order")).await.unwrap();
        let epoch = bench.take(&a).await;
        bench.begin(&a, "order", epoch, "print").await.unwrap();
        if let Some(done) = outcome {
            let name = "print".into();
            let body = Body::Act { name, done };
            bench.report(&a, "order", epoch, 1, body).await.unwrap();
        }
        bench.lapse();
        let orders = bench.poll(&b, &[], 1).await.unwrap();
        // Only the certainty that nothing happened lets it move by itself.
        if outcome == Some(false) {
            assert_eq!(orders.offers[0].epoch, epoch + 1);
            bench.begin(&b, "order", epoch + 1, "print").await.unwrap();
            continue;
        }
        assert!(orders.is_empty(), "{outcome:?}");
        assert_eq!(bench.shown("order").await, Shown::NeedsDecision);
        bench.hub.decide("order", Decision::Retry).await.unwrap();
        let next = bench.take(&b).await;
        // The first machine cannot act in the name of the job any more.
        assert_eq!(
            refused(bench.begin(&a, "order", epoch, "again").await),
            Refusal::Stale
        );
        bench.begin(&b, "order", next, "print").await.unwrap();
    }
}

#[tokio::test]
async fn work_that_is_itself_an_act_outside_waits_for_a_person() {
    let bench = Bench::new();
    let (a, b) = (bench.machine(&[]).await, bench.machine(&[]).await);
    let mut pay = job("pay");
    pay.outward = true;
    bench.hub.assign(pay).await.unwrap();
    let epoch = bench.take(&a).await;
    // Even a confirmed end says nothing about the payment.
    bench.report(&a, "pay", epoch, 1, ended()).await.unwrap();
    assert!(bench.poll(&b, &[], 1).await.unwrap().is_empty());
    assert_eq!(bench.shown("pay").await, Shown::NeedsDecision);
    let result = json!("the bank has it");
    let decision = Decision::Done {
        result: result.clone(),
    };
    let job = bench.hub.decide("pay", decision).await.unwrap();
    assert_eq!((job.phase, job.result), (Phase::Succeeded, Some(result)));
}

#[tokio::test]
async fn a_job_that_ends_every_worker_stops_going_around() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    bench.hub.assign(job("poison")).await.unwrap();
    for _ in 0..Policy::default().tries {
        let epoch = bench.take(&a).await;
        bench.report(&a, "poison", epoch, 1, ended()).await.unwrap();
    }
    assert_eq!(bench.shown("poison").await, Shown::NeedsDecision);
    assert!(bench.poll(&a, &[], 1).await.unwrap().is_empty());
    bench.hub.decide("poison", Decision::Retry).await.unwrap();
    bench.take(&a).await;
}

#[tokio::test]
async fn the_same_id_names_the_same_work_forever() {
    let bench = Bench::new();
    let first = bench.hub.assign(job("build")).await.unwrap();
    assert_eq!(bench.hub.assign(job("build")).await.unwrap(), first);
    let mut other = job("build");
    other.payload = json!("something else");
    assert_eq!(refused(bench.hub.assign(other).await), Refusal::ReusedId);
    assert_eq!(bench.events().await.len(), 1);
}

/// A host that keeps its journal in a store of its own.
#[derive(Default)]
struct Journal {
    seen: Mutex<BTreeSet<String>>,
    results: Mutex<Vec<String>>,
    /// Fail after this many receipts were written.
    crash_after: Mutex<Option<usize>>,
}

impl Inbox for Journal {
    fn accept<'a>(&'a self, receipt: &'a Receipt) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            // The ID and the change belong to one transaction of the host.
            let mut seen = self.seen.lock().unwrap();
            if seen.insert(receipt.id.clone())
                && let Event::Finished { result, .. } = &receipt.event
            {
                self.results.lock().unwrap().push(result.to_string());
            }
            // The host dies after its commit and before the hub hears of it.
            if self
                .crash_after
                .lock()
                .unwrap()
                .take_if(|n| *n == seen.len())
                .is_some()
            {
                return Err(Error::Store("the host died".into()));
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_host_with_its_own_store_takes_each_transition_once() {
    let bench = Bench::new();
    let a = bench.machine(&[]).await;
    bench.hub.assign(job("build")).await.unwrap();
    let epoch = bench.take(&a).await;
    let ack = bench.report(&a, "build", epoch, 1, done("ok")).await;
    ack.unwrap();
    let journal = Journal::default();
    *journal.crash_after.lock().unwrap() = Some(3);
    bench.hub.deliver(&journal).await.unwrap_err();
    // The last receipt comes again, and the host knows it.
    assert_eq!(bench.hub.deliver(&journal).await, Ok(1));
    assert_eq!(*journal.results.lock().unwrap(), ["\"ok\""]);
    assert_eq!(journal.seen.lock().unwrap().len(), 3);
    assert_eq!(bench.hub.deliver(&journal).await, Ok(0));
}

/// Commits and then loses the answer, as a broken connection does.
struct Forgetful(SqliteLedger, AtomicU64);

impl Ledger for Forgetful {
    fn commit(&self, change: Change) -> BoxFuture<'_, Result<Applied, Error>> {
        Box::pin(async move {
            let applied = self.0.commit(change).await?;
            if self.1.fetch_add(1, SeqCst).is_multiple_of(2) {
                return Err(Error::Store("the answer got lost".into()));
            }
            Ok(applied)
        })
    }
}

#[tokio::test]
async fn a_command_can_be_repeated_when_nobody_knows_whether_it_was_committed() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
    let hub = Hub::new(
        Arc::new(Forgetful(ledger, AtomicU64::new(0))),
        Policy::default(),
    );
    hub.assign(job("build")).await.unwrap_err();
    hub.assign(job("build")).await.unwrap();
    hub.stop("build").await.unwrap_err();
    assert_eq!(hub.stop("build").await.unwrap().phase, Phase::Stopped);
    hub.command(Command::Receipts { limit: 9 })
        .await
        .unwrap_err();
    let again = hub.command(Command::Receipts { limit: 9 }).await.unwrap();
    let Reply::Receipts(receipts) = again else {
        panic!("{again:?}")
    };
    let events: Vec<_> = receipts.into_iter().map(|r| r.event).collect();
    assert_eq!(events, [Event::Assigned, Event::StopAsked, Event::Stopped]);
}

#[tokio::test]
async fn the_ledger_file_holds_no_secret() {
    let bench = Bench::new();
    let token = bench.hub.invite(None, Labels::new(), 10).await.unwrap();
    let key = Secret::fresh().unwrap();
    bench
        .enroll(&token.invite, &token.secret, &key.digest())
        .await
        .unwrap();
    let mut read = 0;
    for file in std::fs::read_dir(bench._dir.path()).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        read += bytes.len();
        for secret in [&token.secret, &key] {
            let secret = secret.reveal().as_bytes();
            assert!(!bytes.windows(secret.len()).any(|part| part == secret));
        }
    }
    assert!(read > 0);
}

#[tokio::test]
async fn the_id_of_a_dropped_job_stays_taken() {
    let bench = Bench::new();
    let machine = bench.machine(&[]).await;
    let forget = || Command::Forget {
        job: "build".into(),
    };
    bench.hub.assign(job("build")).await.unwrap();
    let epoch = bench.take(&machine).await;
    assert_eq!(refused(bench.hub.command(forget()).await), Refusal::State);
    bench.hub.decide("build", Decision::Abandon).await.unwrap();
    for _ in 0..2 {
        bench.hub.command(forget()).await.unwrap();
    }
    assert_eq!(refused(bench.hub.job("build").await), Refusal::NoSuchJob);
    // Otherwise the old run's number would be good for the new job as well.
    let again = bench.hub.assign(job("build")).await;
    assert_eq!(refused(again), Refusal::ReusedId);
    let late = bench.report(&machine, "build", epoch, 1, done("old")).await;
    assert_eq!(late.unwrap(), Ack::Stale);
}

#[tokio::test]
async fn asking_about_the_roster_wakes_nobody() {
    let bench = Bench::new();
    bench.hub.assign(job("a")).await.unwrap();
    let mut changes = bench.hub.changes();
    changes.borrow_and_update();
    bench.hub.nodes().await.unwrap();
    bench.hub.jobs(true).await.unwrap();
    bench.hub.job("a").await.unwrap();
    assert!(!changes.has_changed().unwrap());
    bench.hub.stop("a").await.unwrap();
    assert!(changes.has_changed().unwrap());
}
