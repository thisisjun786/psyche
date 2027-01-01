// SPDX-License-Identifier: AGPL-3.0-only
//! The records of the backend parts in PostgreSQL, alone and in a transaction
//! of the product.
use crate::common::{client, config, name};
use psys_backend::{
    Error, Restored,
    channel::{Outbound, Place},
    delivery::{Deliveries, Receipt, Sent, State},
    store::{Change, FileStore, Row, RowError, Store},
};
use psys_ledger_pg::backend::{PgStore, TxStore};
use psys_outlets::projection_test::oracle::Random;
use psys_types::At;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio_postgres::{Client, Config, NoTls};

pub const NOW: At = At(1_000);

pub struct Lab {
    pub admin: Client,
    pub database: String,
    pub config: Config,
}

impl Lab {
    pub async fn new() -> Self {
        let admin = client().await;
        let database = name("backend");
        let sql = format!("CREATE DATABASE {database}");
        admin.batch_execute(&sql).await.unwrap();
        let mut config = config();
        config.dbname(&database);
        Self {
            admin,
            database,
            config,
        }
    }
    pub async fn client(&self) -> Client {
        let (db, driver) = self.config.connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        db
    }
    pub async fn store(&self, name: &str) -> PgStore {
        PgStore::open(self.config.clone(), name, &Restored)
            .await
            .unwrap()
    }
    pub async fn close(self) -> Client {
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.database);
        self.admin.batch_execute(&sql).await.unwrap();
        self.admin
    }
}

pub fn message(text: &str) -> Outbound {
    let place = Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    };
    Outbound::text(place, text)
}

pub fn change(key: &str, expect: u64, body: Option<&str>) -> Change {
    Change {
        key: key.into(),
        expect,
        body: body.map(Into::into),
    }
}

/// What the contract of [`Store`] says, on a map.
fn plain(rows: &mut BTreeMap<String, Row>, changes: &[Change]) -> Result<(), RowError> {
    let mut seen = BTreeSet::new();
    for change in changes {
        let now = rows.get(&change.key).map_or(0, |row| row.version);
        if now != change.expect || !seen.insert(&change.key) {
            return Err(RowError::Conflict);
        }
    }
    for change in changes {
        match &change.body {
            Some(body) => {
                let row = Row {
                    version: change.expect + 1,
                    body: body.clone(),
                };
                rows.insert(change.key.clone(), row);
            }
            None => drop(rows.remove(&change.key)),
        }
    }
    Ok(())
}

const KEYS: [&str; 10] = [
    "a",
    "a/",
    "a/1",
    "a/2",
    "a/\u{10ffff}",
    "a0",
    "A",
    "가/나",
    "가/\u{e000}",
    "it's \"%_\\",
];

fn changes(random: &mut Random, rows: &BTreeMap<String, Row>) -> Vec<Change> {
    let count = random.below(5);
    let one = |random: &mut Random| {
        let key = random.pick(&KEYS);
        let now = rows.get(key).map_or(0, |row| row.version);
        // Now and then someone read too early.
        let expect = if random.below(12) == 0 {
            random.below(4)
        } else {
            now
        };
        let text = format!("{{\"n\":{}, \"\\u0000\": \"글\"}}", random.below(100));
        change(key, expect, (random.below(3) > 0).then_some(text.as_str()))
    };
    (0..count).map(|_| one(random)).collect()
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn every_store_keeps_the_same_contract() {
    let lab = Lab::new().await;
    let (store, neighbour) = (lab.store("one").await, lab.store("two").await);
    neighbour
        .commit(vec![change("a", 0, Some("theirs"))])
        .await
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let file = FileStore::open(folder.path()).unwrap();
    let mut product = lab.client().await;
    let mut rows = BTreeMap::new();
    let mut random = Random(11);
    let (mut saved, mut refused) = (0, 0);
    for round in 0..1_500 {
        let batch = changes(&mut random, &rows);
        let mut next = rows.clone();
        let expected = plain(&mut next, &batch);
        if expected.is_ok() {
            saved += 1
        } else {
            refused += 1
        }
        // The same rows through a transaction of the product, kept or not.
        if random.below(2) == 0 {
            let tx = product.transaction().await.unwrap();
            let inside = store.within(&tx);
            assert_eq!(inside.commit(batch).await, expected, "round {round}");
            // Also a refused change leaves the transaction usable.
            let seen = inside.scan("").await.unwrap();
            assert!(seen.into_iter().eq(next.clone()), "round {round}");
            if random.below(3) == 0 {
                tx.rollback().await.unwrap();
            } else {
                tx.commit().await.unwrap();
                rows = next;
            }
        } else {
            assert_eq!(store.commit(batch).await, expected, "round {round}");
            rows = next;
        }
        let key = random.pick(&KEYS);
        assert_eq!(store.get(key).await.unwrap(), rows.get(key).cloned());
        let prefix = random.pick(&[
            "",
            "a",
            "a/",
            "a/\u{10ffff}",
            "가/",
            "it's",
            "z",
            "\u{10ffff}",
        ]);
        let found = store.scan(prefix).await.unwrap();
        let own = rows.iter().filter(|(key, _)| key.starts_with(prefix));
        let own: Vec<_> = own.map(|(key, row)| (key.clone(), row.clone())).collect();
        assert_eq!(found, own, "round {round} {prefix:?}");
    }
    assert!(
        saved > 500 && refused > 100,
        "{saved} saved, {refused} refused"
    );
    let own: Vec<_> = neighbour.scan("").await.unwrap();
    assert_eq!(own.len(), 1);
    // The file store agrees. It syncs every commit, so fewer rounds.
    let mut rows = BTreeMap::new();
    for round in 0..100 {
        let batch = changes(&mut random, &rows);
        let expected = plain(&mut rows, &batch);
        assert_eq!(file.commit(batch).await, expected, "round {round}");
        assert!(file.scan("").await.unwrap().into_iter().eq(rows.clone()));
    }
    let zero = change("a\0", 0, Some("x"));
    assert!(matches!(
        store.commit(vec![zero]).await,
        Err(RowError::Invalid(_))
    ));
    assert_eq!(store.get("a\0").await.unwrap(), None);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_delivery_stands_exactly_if_the_products_row_does() {
    let lab = Lab::new().await;
    let store = lab.store("one").await;
    let mut product = lab.client().await;
    product
        .batch_execute("CREATE TABLE goals (id text PRIMARY KEY)")
        .await
        .unwrap();
    for (keep, count) in [(false, 0), (true, 1)] {
        let tx = product.transaction().await.unwrap();
        tx.execute("INSERT INTO goals VALUES ('7')", &[])
            .await
            .unwrap();
        let inside = TxStore::new(&tx, "one");
        let ledger = Deliveries::new(&inside);
        ledger
            .enqueue("goal-7", &message("Done"), NOW)
            .await
            .unwrap();
        assert_eq!(ledger.claim("goal-7", NOW).await, Err(Error::NotDurable));
        if keep {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let open = Deliveries::new(&store).open().await.unwrap();
        assert_eq!(open.len(), count);
        let sql = "SELECT count(*) FROM goals";
        let goals: i64 = product.query_one(sql, &[]).await.unwrap().get(0);
        assert_eq!(goals, i64::try_from(count).unwrap());
    }
    // Cancelling joins the product's change as well.
    let tx = product.transaction().await.unwrap();
    let inside = store.within(&tx);
    Deliveries::new(&inside)
        .cancel("goal-7", NOW)
        .await
        .unwrap();
    let still = Deliveries::new(&store)
        .get("goal-7")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still.state, State::Planned);
    tx.commit().await.unwrap();
    let ledger = Deliveries::new(&store);
    assert_eq!(ledger.claim("goal-7", NOW).await, Err(Error::Finished));
    lab.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn programs_that_share_a_store_send_once_and_never_after_a_cancel() {
    let lab = Lab::new().await;
    let mut stores = Vec::new();
    for _ in 0..6 {
        stores.push(Arc::new(lab.store("one").await));
    }
    let (mut sent, mut cancelled) = (0, 0);
    for round in 0..60 {
        let id = format!("report-{round}");
        let first = Deliveries::new(stores[0].as_ref());
        first
            .enqueue(&id, &message("Six o'clock"), NOW)
            .await
            .unwrap();
        let tasks: Vec<_> = (0..stores.len())
            .map(|own| {
                let (store, id) = (stores[(own + round) % stores.len()].clone(), id.clone());
                tokio::spawn(async move {
                    let ledger = Deliveries::new(store.as_ref());
                    if own == 0 {
                        return (0, usize::from(ledger.cancel(&id, NOW).await.is_ok()));
                    }
                    // In every other round the cancel gets a head start.
                    if round % 2 == 1 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    match ledger.claim(&id, NOW).await {
                        Ok(attempt) => {
                            let receipt = Receipt {
                                message: id.clone(),
                                at_ms: 1,
                            };
                            let sent = Sent::Delivered(receipt);
                            let done = ledger.settle(&id, attempt.number, sent, NOW).await;
                            assert!(matches!(done.unwrap().state, State::Delivered(_)));
                            (1, 0)
                        }
                        Err(Error::InFlight | Error::Finished) => (0, 0),
                        Err(other) => panic!("{other}"),
                    }
                })
            })
            .collect();
        let mut ends = (0, 0);
        for task in tasks {
            let (a, b) = task.await.unwrap();
            ends = (ends.0 + a, ends.1 + b);
        }
        assert_eq!(ends.0 + ends.1, 1, "round {round}: {ends:?}");
        sent += ends.0;
        cancelled += ends.1;
    }
    // Who wins depends on the machine. Every round had exactly one winner.
    println!("{sent} sent, {cancelled} cancelled");
    let notices = Deliveries::new(stores[0].as_ref()).notices().await;
    assert_eq!(notices.unwrap().len(), 60);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_lost_connection_is_replaced_and_a_newer_schema_refused() {
    let lab = Lab::new().await;
    let store = lab.store("one").await;
    store.commit(vec![change("a", 0, Some("1"))]).await.unwrap();
    let db = lab.client().await;
    let others = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                  WHERE datname=current_database() AND pid<>pg_backend_pid()";
    db.query(others, &[]).await.unwrap();
    // The first call may still meet the dead connection.
    let _ = store.get("a").await;
    assert_eq!(store.get("a").await.unwrap().unwrap().body, "1");
    db.batch_execute("INSERT INTO psyche_backend.migrations VALUES (3)")
        .await
        .unwrap();
    assert!(
        PgStore::open(lab.config.clone(), "one", &Restored)
            .await
            .is_err()
    );
    drop(db);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn overlapping_changes_in_one_transaction_take_back_only_themselves() {
    let lab = Lab::new().await;
    let store = lab.store("one").await;
    let mut db = lab.client().await;
    let tx = db.transaction().await.unwrap();
    let within = store.within(&tx);
    for round in 0..50 {
        let (good, other) = (format!("good/{round}"), format!("other/{round}"));
        let (saved, refused, also) = tokio::join!(
            within.commit(vec![change(&good, 0, Some("1"))]),
            within.commit(vec![change("nothing", 7, Some("1"))]),
            within.commit(vec![change(&other, 0, Some("1"))]),
        );
        assert_eq!(saved, Ok(()));
        assert_eq!(refused, Err(RowError::Conflict));
        assert_eq!(also, Ok(()));
    }
    tx.commit().await.unwrap();
    assert_eq!(store.scan("").await.unwrap().len(), 100);
    drop((store, db));
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_row_that_has_to_be_absent_stays_absent_until_the_commit() {
    let lab = Lab::new().await;
    let store = lab.store("one").await;
    let mut db = lab.client().await;
    let tx = db.transaction().await.unwrap();
    // Each writer saves one row on the condition that the other's is not there.
    let first = vec![change("a", 0, None), change("b", 0, Some("1"))];
    let second = vec![change("b", 0, None), change("a", 0, Some("1"))];
    assert_eq!(store.within(&tx).commit(first).await, Ok(()));
    let (late, ()) = tokio::join!(store.commit(second), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(late, Err(RowError::Conflict));
    assert_eq!(store.get("a").await.unwrap(), None);
    assert!(store.get("b").await.unwrap().is_some());
    drop((store, db));
    lab.close().await;
}
