// SPDX-License-Identifier: AGPL-3.0-only
//! The hub's ledger and a product's journal in one PostgreSQL database.
mod common;
use common::{client, config, name};
use psys_fleet::{
    BoxFuture, Change, Error, Ledger, Refusal,
    key::{Digest, Secret},
    records::*,
    sqlite::SqliteLedger,
};
use psys_fleet_pg::{FleetLedger, Journal, apply_in, install};
use serde_json::json;
use std::{
    future::poll_fn,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::Poll as Step,
};
use tokio_postgres::{Client, Config, NoTls, Transaction};

struct Lab {
    admin: Client,
    database: String,
    config: Config,
    db: Client,
}

impl Lab {
    async fn new() -> Self {
        let admin = client().await;
        let database = name("fleet");
        let sql = format!("CREATE DATABASE {database}");
        admin.batch_execute(&sql).await.unwrap();
        let mut config = config();
        config.dbname(&database);
        let (db, driver) = config.connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        // The product's own table. A check stands in for any of its rules.
        db.batch_execute(
            "CREATE TABLE goals (receipt text PRIMARY KEY, job text NOT NULL,
                                 event text NOT NULL CHECK (event <> 'forbidden'))",
        )
        .await
        .unwrap();
        Self {
            admin,
            database,
            config,
            db,
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        let sql = format!("SELECT count(*) FROM {sql}");
        self.db.query_one(&sql, &[]).await.unwrap().get(0)
    }

    async fn close(self) {
        drop(self.db);
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.database);
        self.admin.batch_execute(&sql).await.unwrap();
    }
}

fn change(at: u64, command: Command) -> Change {
    Change {
        at,
        policy: Policy {
            tries: 100,
            ..Policy::default()
        },
        command,
    }
}

fn job(id: &str) -> NewJob {
    NewJob {
        id: id.into(),
        payload: json!({"text": "a\u{0}b '\" 서울"}),
        needs: Labels::new(),
        node: None,
        outward: false,
    }
}

async fn machine(ledger: &FleetLedger, id: &str) -> Proof {
    let key: Digest = Secret::fresh().unwrap().digest();
    let command = Command::Local {
        id: id.into(),
        name: id.into(),
        key: key.clone(),
        facts: Labels::new(),
    };
    ledger.commit(change(1, command)).await.unwrap();
    Proof {
        node: id.into(),
        key,
    }
}

fn ask(by: &Proof, at: u64) -> Change {
    let poll = Poll {
        version: None,
        held: vec![],
        room: 1,
        wait: 0,
    };
    let by = by.clone();
    let first = true;
    change(at, Command::Poll { by, poll, first })
}

fn tell(by: &Proof, at: u64, epoch: u64, result: &str) -> Change {
    let report = Report {
        job: "build".into(),
        epoch,
        n: 1,
        body: Body::Finished {
            ok: true,
            result: json!(result),
        },
    };
    let by = by.clone();
    let reports = vec![report];
    change(at, Command::Report { by, reports })
}

fn offers(reply: Reply) -> Vec<u64> {
    let Reply::Orders(orders) = reply else {
        panic!("{reply:?}")
    };
    orders.offers.iter().map(|offer| offer.epoch).collect()
}

/// Writes each transition into the product's table.
#[derive(Default)]
struct Goals {
    refuse: AtomicBool,
}

impl Journal for Goals {
    fn record<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        receipt: &'a Receipt,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let event = if self.refuse.load(SeqCst) {
                "forbidden"
            } else {
                "fine"
            };
            tx.execute(
                "INSERT INTO goals VALUES ($1,$2,$3)",
                &[&receipt.id, &receipt.job, &event],
            )
            .await
            .map(drop)
            .map_err(|_| Error::Store("the goal was refused".into()))
        })
    }
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_transition_and_the_products_record_commit_together_or_not_at_all() {
    let lab = Lab::new().await;
    let goals = Arc::new(Goals::default());
    let ledger = FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    let ledger = ledger.with_journal(goals.clone());
    let who = machine(&ledger, "a").await;
    let assign = change(2, Command::Assign(job("build")));
    ledger.commit(assign.clone()).await.unwrap();
    ledger.commit(assign).await.unwrap();
    assert_eq!(lab.count("goals").await, 1);
    let taken = ledger.commit(ask(&who, 3)).await.unwrap();
    assert_eq!(offers(taken.reply), [1]);

    // The product cannot write, so the result does not count either.
    goals.refuse.store(true, SeqCst);
    let result = tell(&who, 4, 1, "ok");
    ledger.commit(result.clone()).await.unwrap_err();
    assert_eq!(lab.count("goals").await, 2);
    let running = "psyche_fleet.records WHERE kind='job' AND body LIKE '%\"phase\":\"running\"%'";
    assert_eq!(lab.count(running).await, 1);

    // The worker still has it in its spool and sends it again, twice.
    goals.refuse.store(false, SeqCst);
    for expected in [Ack::Committed, Ack::Repeated] {
        let applied = ledger.commit(result.clone()).await.unwrap();
        assert_eq!(applied.reply, Reply::Acks(vec![expected]));
    }
    assert_eq!(lab.count("goals").await, 3);
    // The journal has them, so nothing waits for a second delivery.
    assert_eq!(lab.count("psyche_fleet.receipts").await, 0);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_product_assigns_inside_its_own_transaction() {
    let mut lab = Lab::new().await;
    let tx = lab.db.transaction().await.unwrap();
    install(&tx).await.unwrap();
    tx.commit().await.unwrap();
    for keep in [false, true] {
        let tx = lab.db.transaction().await.unwrap();
        let assign = change(1, Command::Assign(job("build")));
        let applied = apply_in(&tx, "main", &assign).await.unwrap();
        assert_eq!(applied.receipts.len(), 1);
        tx.execute(
            "INSERT INTO goals VALUES ($1,'build','accepted')",
            &[&applied.receipts[0].id],
        )
        .await
        .unwrap();
        if keep {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        assert_eq!(lab.count("goals").await, i64::from(keep));
        let jobs = lab.count("psyche_fleet.records WHERE kind='job'").await;
        assert_eq!(jobs, i64::from(keep));
    }
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_hub_moves_here_from_its_file_once() {
    let lab = Lab::new().await;
    let dir = tempfile::tempdir().unwrap();
    let file = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
    for id in ["gone", "build"] {
        let assign = Command::Assign(job(id));
        file.commit(change(1, assign)).await.unwrap();
    }
    let stop = Command::Stop { job: "gone".into() };
    file.commit(change(2, stop)).await.unwrap();
    let forget = Command::Forget { job: "gone".into() };
    file.commit(change(3, forget)).await.unwrap();

    let here = FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    let other = FleetLedger::open(lab.config.clone(), "other").await;
    let assign = Command::Assign(job("else"));
    other.unwrap().commit(change(1, assign)).await.unwrap();
    // A crash can repeat the move.
    for _ in 0..2 {
        here.adopt(&file.contents().unwrap()).await.unwrap();
    }
    let reads = [
        Command::Jobs { all: true },
        Command::Receipts { limit: 9 },
        // A forgotten ID is still not given out again.
        Command::Assign(job("gone")),
    ];
    for read in reads {
        let there = file.commit(change(4, read.clone())).await;
        assert_eq!(here.commit(change(4, read)).await, there);
    }
    let assign = Command::Assign(job("next"));
    here.commit(change(5, assign)).await.unwrap();
    let refused = here.adopt(&file.contents().unwrap()).await;
    assert!(matches!(refused, Err(Error::Store(_))));
    let jobs = lab.count("psyche_fleet.records WHERE hub='main' AND kind='job'");
    assert_eq!(jobs.await, 2);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn two_machines_that_ask_at_once_never_get_the_same_number() {
    let lab = Lab::new().await;
    let one = FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    let two = FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    let (a, b) = (machine(&one, "a").await, machine(&two, "b").await);
    let assign = Command::Assign(job("build"));
    one.commit(change(2, assign)).await.unwrap();
    let (mut at, mut last) = (10, 0);
    for _ in 0..5 {
        at += 100_000;
        let (x, y) = tokio::join!(one.commit(ask(&a, at)), two.commit(ask(&b, at)));
        let (x, y) = (offers(x.unwrap().reply), offers(y.unwrap().reply));
        // The earlier holder may get its own number again.
        let [epoch] = [x.clone(), y].concat()[..] else {
            panic!("not exactly one holder")
        };
        assert!(epoch >= last);
        last = epoch;
        let other = if x.is_empty() { &a } else { &b };
        at += 100_000;
        let taken = one.commit(ask(other, at)).await.unwrap();
        assert_eq!(offers(taken.reply), [last + 1]);
        last += 1;
    }
    // Only the last number still counts, whoever sends it.
    for who in [&a, &b] {
        let applied = one.commit(tell(who, at + 1, last - 1, "old")).await;
        assert_eq!(applied.unwrap().reply, Reply::Acks(vec![Ack::Stale]));
    }
    let done = "psyche_fleet.records WHERE kind='job' AND NOT open";
    assert_eq!(lab.count(done).await, 0);

    // Another hub in the same database knows nothing of this one.
    let other = FleetLedger::open(lab.config.clone(), "other")
        .await
        .unwrap();
    let refused = other.commit(ask(&a, at)).await;
    assert_eq!(refused, Err(Error::Refused(Refusal::Key)));
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_caller_that_goes_away_leaves_nothing_half_done() {
    let lab = Lab::new().await;
    let ledger = FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    for steps in 0..12 {
        let id = format!("job-{steps}");
        let mut commit = pin!(ledger.commit(change(1, Command::Assign(job(&id)))));
        // Drop the request after a few of its round trips.
        for _ in 0..steps {
            let step = poll_fn(|cx| Step::Ready(commit.as_mut().poll(cx))).await;
            if step.is_ready() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }
    }
    for steps in 0..12 {
        let id = format!("job-{steps}");
        let assign = change(1, Command::Assign(job(&id)));
        ledger.commit(assign).await.unwrap();
    }
    let jobs = lab.count("psyche_fleet.records WHERE kind='job'").await;
    assert_eq!((jobs, lab.count("psyche_fleet.receipts").await), (12, 12));
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_newer_schema_is_refused() {
    let lab = Lab::new().await;
    FleetLedger::open(lab.config.clone(), "main").await.unwrap();
    let sql = "INSERT INTO psyche_fleet.migrations VALUES (999)";
    lab.db.execute(sql, &[]).await.unwrap();
    let error = FleetLedger::open(lab.config.clone(), "main").await.err();
    assert!(error.unwrap().to_string().contains("newer"));
    lab.close().await;
}
