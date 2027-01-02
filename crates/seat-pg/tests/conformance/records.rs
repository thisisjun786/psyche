// SPDX-License-Identifier: AGPL-3.0-only
//! Who may read and change the records of the backend parts, and how long they
//! last: logins without rights on the schema, withdrawals, and backups.
use super::backend::{Lab, NOW, change, message};
use crate::common::name;
use psys_backend::{
    Error, Restored,
    approval::{ActKind, Ending, Question, Relay, SurfaceKeys, Vote},
    channel::{Author, Batch, Channels, Inbound, Outbound, Sends, handled, waiting},
    clock::{Clock, Misfire, Plan as Schedule, When},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::{RowError, Store},
};
use psys_ledger_pg::{
    LedgerAttempts, PostgresSeat,
    backend::{PgStore, Subject, TxStore},
};
use psys_outlets::BoxFuture;
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Backups, Ledger, Plan, Stage},
};
use psys_types::{At, SourceRef};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_postgres::{Client, Config, NoTls};

async fn connect(config: &Config) -> Client {
    let (db, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db
}

impl Lab {
    /// A login with no rights of its own.
    async fn login(&self, kind: &str) -> (String, Config) {
        let role = name(kind);
        let sql = format!("CREATE ROLE {role} LOGIN");
        self.admin.batch_execute(&sql).await.unwrap();
        let mut config = self.config.clone();
        config.user(&role);
        (role, config)
    }

    async fn end(self, roles: &[&str]) {
        let admin = self.close().await;
        for role in roles {
            let sql = format!("DROP ROLE {role}");
            admin.batch_execute(&sql).await.unwrap();
        }
    }
}

fn refused(result: Result<PgStore, RowError>) -> bool {
    matches!(result, Err(RowError::Unsure(text)) if text.contains("PgStore::grant"))
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_login_without_rights_on_the_schema_uses_the_store_it_was_granted() {
    let lab = Lab::new().await;
    let (role, app) = lab.login("app").await;
    assert!(
        refused(PgStore::open(app.clone(), "one", &Restored).await),
        "no tables"
    );
    PgStore::migrate(lab.config.clone()).await.unwrap();
    assert!(
        refused(PgStore::open(app.clone(), "one", &Restored).await),
        "no grant"
    );
    for (store, login) in [
        ("one", "postgres"),
        ("one", "nobody at all"),
        ("", role.as_str()),
    ] {
        let granted = PgStore::grant(lab.config.clone(), store, login).await;
        assert!(granted.is_err(), "{store:?} {login:?}");
    }
    // Once for each installation. Again is harmless.
    for _ in 0..2 {
        PgStore::grant(lab.config.clone(), "one", &role)
            .await
            .unwrap();
    }
    assert!(
        refused(PgStore::open(app.clone(), "two", &Restored).await),
        "another store"
    );
    let store = PgStore::open(app.clone(), "one", &Restored).await.unwrap();
    let ledger = Deliveries::new(&store);
    ledger.enqueue("first", &message("1"), NOW).await.unwrap();
    let attempt = ledger.claim("first", NOW).await.unwrap();
    let receipt = Receipt {
        message: "9".into(),
        at_ms: 1,
    };
    ledger
        .settle("first", attempt.number, Sent::Delivered(receipt), NOW)
        .await
        .unwrap();
    ledger
        .noted(&ledger.notices().await.unwrap()[0])
        .await
        .unwrap();
    ledger.forget(At(NOW.0 + 1), |_| true).await.unwrap();
    assert!(store.scan("").await.unwrap().is_empty());

    // The same login inside its own transaction, next to other stores.
    PgStore::grant(lab.config.clone(), "two", &role)
        .await
        .unwrap();
    let mut db = connect(&app).await;
    let tx = db.transaction().await.unwrap();
    let (one, two) = (store.within(&tx), TxStore::new(&tx, "two"));
    one.commit(vec![change("a", 0, Some("1"))]).await.unwrap();
    two.commit(vec![change("a", 0, Some("2"))]).await.unwrap();
    assert_eq!(one.get("a").await.unwrap().unwrap().body, "1");
    assert_eq!(two.get("a").await.unwrap().unwrap().body, "2");
    let other = TxStore::new(&tx, "three");
    assert_eq!(other.get("a").await.unwrap(), None);
    assert!(other.commit(vec![change("a", 0, Some("3"))]).await.is_err());
    // A refused change leaves the transaction usable.
    tx.commit().await.unwrap();
    assert_eq!(store.get("a").await.unwrap().unwrap().body, "1");
    for sql in [
        "CREATE TABLE psyche_backend.mine ()",
        "ALTER TABLE psyche_backend.rows DISABLE ROW LEVEL SECURITY",
        "INSERT INTO psyche_backend.migrations VALUES (9)",
        "SELECT * FROM psyche_backend.access",
        "TRUNCATE psyche_backend.rows",
    ] {
        assert!(db.batch_execute(sql).await.is_err(), "{sql}");
    }
    drop((store, db));
    lab.end(&[&role]).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn stores_that_share_a_transaction_take_turns() {
    let lab = Lab::new().await;
    PgStore::migrate(lab.config.clone()).await.unwrap();
    let (role, app) = lab.login("app").await;
    for store in ["one", "two"] {
        PgStore::grant(lab.config.clone(), store, &role)
            .await
            .unwrap();
    }
    let mut db = connect(&app).await;
    let tx = db.transaction().await.unwrap();
    let (one, two) = (TxStore::new(&tx, "one"), TxStore::new(&tx, "two"));
    for round in 0..50 {
        let key = format!("a/{round}");
        let (a, refused, b) = tokio::join!(
            one.commit(vec![change(&key, 0, Some("1"))]),
            two.commit(vec![change("nothing", 7, Some("2"))]),
            two.commit(vec![change(&key, 0, Some("2"))]),
        );
        assert_eq!((a, refused, b), (Ok(()), Err(RowError::Conflict), Ok(())));
        let (a, b, all) = tokio::join!(one.get(&key), two.get(&key), one.scan("a/"));
        assert_eq!(a.unwrap().unwrap().body, "1", "round {round}");
        assert_eq!(b.unwrap().unwrap().body, "2", "round {round}");
        assert_eq!(all.unwrap().len(), round + 1);
    }
    tx.commit().await.unwrap();
    drop(db);
    lab.end(&[&role]).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn no_login_reads_or_changes_the_store_of_another() {
    let lab = Lab::new().await;
    // The owner of the tables is an ordinary login here, as on a managed server.
    let (owner, owning) = lab.login("owner").await;
    let sql = format!("ALTER DATABASE {} OWNER TO {owner}", lab.database);
    lab.admin.batch_execute(&sql).await.unwrap();
    PgStore::migrate(owning.clone()).await.unwrap();
    let (ours, our) = lab.login("ours").await;
    let (theirs, their) = lab.login("theirs").await;
    PgStore::grant(owning.clone(), "ours", &ours).await.unwrap();
    PgStore::grant(owning.clone(), "theirs", &theirs)
        .await
        .unwrap();
    let mine = PgStore::open(our.clone(), "ours", &Restored).await.unwrap();
    let other = PgStore::open(their, "theirs", &Restored).await.unwrap();
    for (store, text) in [(&mine, "mine"), (&other, "secret")] {
        store
            .commit(vec![change("a", 0, Some(text))])
            .await
            .unwrap();
    }

    let db = connect(&our).await;
    let count = async |db: &Client, sql: &str| db.execute(sql, &[]).await.unwrap();
    assert_eq!(count(&db, "SELECT FROM psyche_backend.rows").await, 0);
    for setting in [
        "SET psyche_backend.store='theirs'",
        "SET psyche_backend.every_store='on'",
        "SET psyche_backend.store='ours'",
    ] {
        db.batch_execute(setting).await.unwrap();
        for sql in [
            "SELECT FROM psyche_backend.rows WHERE store='theirs'",
            "UPDATE psyche_backend.rows SET body='x' WHERE store='theirs'",
            "DELETE FROM psyche_backend.rows WHERE store='theirs'",
        ] {
            assert_eq!(count(&db, sql).await, 0, "{setting} {sql}");
        }
        for sql in [
            "INSERT INTO psyche_backend.rows VALUES ('theirs','b',1,'x')",
            "INSERT INTO psyche_backend.links VALUES ('theirs','clock/b',1,'x')",
        ] {
            assert!(db.batch_execute(sql).await.is_err(), "{setting} {sql}");
        }
    }
    assert_eq!(count(&db, "SELECT FROM psyche_backend.rows").await, 1);
    let moved = "UPDATE psyche_backend.rows SET store='theirs', key='b'";
    assert!(db.batch_execute(moved).await.is_err());
    // The policies bind the owner as well, until it names a store.
    let db = connect(&owning).await;
    assert_eq!(count(&db, "SELECT FROM psyche_backend.rows").await, 0);
    let owners = PgStore::open(owning, "ours", &Restored).await.unwrap();
    assert_eq!(owners.scan("").await.unwrap().len(), 1);
    assert_eq!(other.get("a").await.unwrap().unwrap().body, "secret");
    drop((mine, other, owners, db));
    lab.end(&[&ours, &theirs, &owner]).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn rows_from_before_the_policies_stay_and_need_no_step() {
    let lab = Lab::new().await;
    let db = lab.client().await;
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_backend;
         CREATE TABLE psyche_backend.migrations (version integer PRIMARY KEY);",
        include_str!("../../../storage/migrations/backend/001.sql"),
        "INSERT INTO psyche_backend.migrations VALUES (1);
         INSERT INTO psyche_backend.rows VALUES ('one','a',7,'old'),('two','a',1,'other');"
    ))
    .await
    .unwrap();
    let store = lab.store("one").await;
    let rows = store.scan("").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].1.version, rows[0].1.body.as_str()), (7, "old"));
    store
        .commit(vec![change("a", 7, Some("new"))])
        .await
        .unwrap();
    assert_eq!(lab.store("two").await.scan("").await.unwrap().len(), 1);
    drop((store, db));
    lab.close().await;
}

fn question(act: u64) -> Question {
    Question {
        product: "harbor".into(),
        person: "ann".into(),
        agent: "mate".into(),
        session: "main".into(),
        run: 1,
        act_id: act,
        revision: 1,
        kind: ActKind::Outward,
        tool: "mail".into(),
        args: "private words".into(),
        summary: "private words".into(),
        reversible: false,
        expires_ms: u64::MAX,
    }
}

const KEY: [u8; 32] = [7; 32];

fn relay(store: &Arc<PgStore>) -> Relay {
    let mut keys = SurfaceKeys::default();
    keys.add("phone", "ann", KEY.to_vec()).unwrap();
    Relay::new(store.clone(), Box::new(keys))
}

fn hourly() -> Schedule {
    let when = When::Every {
        every_ms: 3_600_000,
        from_ms: 3_600_000,
    };
    Schedule::new(when, Misfire::CatchUp { most: 1_000 })
}

fn batch(ids: &[&str]) -> Batch {
    let text = |id: &&str| Inbound {
        id: (*id).into(),
        place: message("").place,
        author: Author {
            id: "7".into(),
            name: "Ann".into(),
            automated: false,
        },
        text: "private words".into(),
        attachments: Vec::new(),
        reply_to: None,
        sent_ms: 1,
    };
    Batch {
        messages: ids.iter().map(text).collect(),
        cursor: Some("next".into()),
    }
}

/// Everything that the backend parts keep under one ID.
async fn fill(store: &Arc<PgStore>, id: &str, act: u64) {
    let clock = Clock::new(store.as_ref());
    clock.put(id, hourly(), At(0)).await.unwrap();
    let ledger = Deliveries::new(store.as_ref());
    for kind in ["open", "done", "flying"] {
        let id = format!("{id}-{kind}");
        ledger
            .enqueue(&id, &message("private words"), NOW)
            .await
            .unwrap();
    }
    ledger.cancel(&format!("{id}-done"), NOW).await.unwrap();
    ledger.claim(&format!("{id}-flying"), NOW).await.unwrap();
    relay(store).ask(&question(act), NOW).await.unwrap();
    let channels = Channels::default();
    channels
        .accept(store.as_ref(), "post", &batch(&[id]), NOW)
        .await
        .unwrap();
}

async fn tie(store: &PgStore, id: &str, act: u64, seat: i64, source: &str) -> Result<(), RowError> {
    let card = question(act).card_id();
    let deliveries = ["open", "done", "flying"].map(|kind| format!("{id}-{kind}"));
    for delivery in &deliveries {
        let subject = Subject::Delivery(delivery);
        store.made_from(subject, seat, source).await?;
    }
    let message = Subject::Message {
        channel: "post",
        id,
    };
    for subject in [Subject::Schedule(id), Subject::Approval(&card), message] {
        store.made_from(subject, seat, source).await?;
    }
    Ok(())
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

/// A record of the seat that was made from the source `parent`.
async fn derive(db: &Client, seat: i64, parent: &str) -> String {
    db.batch_execute(&format!(
        "UPDATE psyche_seat.seats SET last_record=1 WHERE id={seat};
         INSERT INTO psyche_seat.sources VALUES ({seat},'record:1',1,NULL);
         INSERT INTO psyche_seat.records VALUES ({seat},1,'mind','{{harbor,ann,mate}}','step',
             'note',1,'a summary',ARRAY['{parent}'],ARRAY[1]);
         INSERT INTO psyche_seat.edges VALUES ({seat},'{parent}',1)"
    ))
    .await
    .unwrap();
    "record:1".into()
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_withdrawal_removes_every_record_made_from_the_source() {
    let lab = Lab::new().await;
    // The tables can be there before the seat is, and the login knows no seat.
    let (role, app) = lab.login("app").await;
    PgStore::migrate(lab.config.clone()).await.unwrap();
    PgStore::grant(lab.config.clone(), "one", &role)
        .await
        .unwrap();
    let store = Arc::new(PgStore::open(app, "one", &Restored).await.unwrap());
    let seat = PostgresSeat::open(lab.config.clone(), "main")
        .await
        .unwrap();
    let number = seat.product_seat_id();
    for id in ["letter", "other"] {
        seat.register_source(&source(id)).await.unwrap();
    }
    let summary = derive(&lab.client().await, number, "letter").await;
    let unknown = store
        .made_from(Subject::Delivery("x"), number, "never registered")
        .await;
    assert!(matches!(unknown, Err(RowError::Invalid(_))));
    // Tied before the records are made, as the contract asks.
    tie(&store, "direct", 1, number, "letter").await.unwrap();
    tie(&store, "derived", 2, number, &summary).await.unwrap();
    tie(&store, "kept", 3, number, "other").await.unwrap();
    for (id, act) in [("direct", 1), ("derived", 2), ("kept", 3), ("free", 4)] {
        fill(&store, id, act).await;
    }
    // The ID of this schedule starts as that of the other one and a slot.
    let clock = Clock::new(store.as_ref());
    clock.put("direct@5", hourly(), At(0)).await.unwrap();
    clock.poll(At(3_700_000)).await.unwrap();
    let bodies = async || {
        let rows = store.scan("").await.unwrap();
        rows.into_iter().map(|(key, _)| key).collect::<Vec<_>>()
    };
    let before = bodies().await;
    seat.withdraw("letter").await.unwrap();
    let after = bodies().await;
    let gone: Vec<_> = before.iter().filter(|key| !after.contains(key)).collect();
    // Each: schedule, fire, three deliveries, two still open, a notice, the card
    // with its open row, and the message.
    assert_eq!(gone.len(), 2 * 11, "{gone:#?}");
    for key in &after {
        let bookkeeping = key.starts_with("channel/seen/") || key.starts_with("channel/cursor/");
        let named = key.contains("derived") || key.contains("direct");
        assert!(bookkeeping || !named || key.contains("direct@5"), "{key}");
    }
    assert_eq!(clock.unfinished().await.unwrap().len(), 3);

    // Nothing brings them back: not the same ID, and not the provider.
    let ledger = Deliveries::new(store.as_ref());
    let words = message("private words");
    let again = ledger.enqueue("direct-open", &words, NOW).await;
    assert!(matches!(again, Err(Error::Invalid(_))));
    let late = Sent::Delivered(Receipt {
        message: "9".into(),
        at_ms: 1,
    });
    let late = ledger.settle("direct-flying", 1, late, NOW).await;
    assert_eq!(late, Err(Error::NoSuch));
    assert!(tie(&store, "new", 5, number, "letter").await.is_err());
    let channels = Channels::default();
    let taken = channels
        .accept(store.as_ref(), "post", &batch(&["direct"]), NOW)
        .await;
    assert_eq!(taken.unwrap(), 0);
    assert_eq!(waiting(store.as_ref()).await.unwrap().len(), 2);
    handled(store.as_ref(), "post", "kept").await.unwrap();
    drop((store, seat));
    lab.end(&[&role]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_record_that_races_a_withdrawal_is_removed_or_refused() {
    let lab = Lab::new().await;
    let store = Arc::new(lab.store("one").await);
    let seat = PostgresSeat::open(lab.config.clone(), "main")
        .await
        .unwrap();
    let seat = Arc::new(seat);
    let number = seat.product_seat_id();
    let (mut made, mut refused) = (0, 0);
    for round in 0..60 {
        let id = format!("letter-{round}");
        seat.register_source(&source(&id)).await.unwrap();
        let (writer, letter) = (store.clone(), id.clone());
        let mut product = lab.client().await;
        let write = tokio::spawn(async move {
            let tx = product.transaction().await.unwrap();
            let inside = writer.within(&tx);
            inside
                .made_from(Subject::Delivery(&letter), number, &letter)
                .await?;
            let ledger = Deliveries::new(&inside);
            ledger.enqueue(&letter, &message("words"), NOW).await?;
            tokio::time::sleep(Duration::from_millis(round % 5)).await;
            tx.commit().await.unwrap();
            Ok::<_, Error>(())
        });
        tokio::time::sleep(Duration::from_millis(round % 7)).await;
        seat.withdraw(&id).await.unwrap();
        match write.await.unwrap() {
            Ok(()) => made += 1,
            Err(Error::Invalid(_)) => refused += 1,
            Err(other) => panic!("{other}"),
        }
        assert!(store.scan("").await.unwrap().is_empty(), "round {round}");
    }
    println!("{made} made and removed, {refused} refused");
    drop((store, seat));
    lab.close().await;
}

async fn restored(target: &Config, folder: &Path, plan: &Plan, log: &Ledger, set: &str) {
    PostgresSeat::prepare(target.clone()).await.unwrap();
    let mut db = connect(target).await;
    let dest = folder.join(format!("{set}-files"));
    plan.restore(&mut db, &folder.join(set), &dest, log)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_backup_brings_the_records_back_without_doing_anything_twice() {
    // Also for an owner without BYPASSRLS, whom the policies bind.
    let (lab, target) = (Lab::new().await, Lab::new().await);
    let (owner, source_db) = lab.login("owner").await;
    for database in [&lab.database, &target.database] {
        let sql = format!("ALTER DATABASE {database} OWNER TO {owner}");
        lab.admin.batch_execute(&sql).await.unwrap();
    }
    let mut target_db = target.config.clone();
    target_db.user(&owner);
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let log = Ledger::create(folder).unwrap();
    let plan = Plan::new(&[]).unwrap();
    let files = LargeFiles::built_in(folder.join("files"));

    let seat = PostgresSeat::open(source_db.clone(), "main").await.unwrap();
    let writing = log.clone();
    let seat = seat.with_withdrawal_log(move |id, seat, root| {
        writing
            .withdraw(id, seat, root)
            .map_err(std::io::Error::other)
    });
    let mut db = connect(&source_db).await;
    log.enroll(&mut db).await.unwrap();
    let number = seat.product_seat_id();
    // An installation without such records gets the same backup as before.
    plan.capture(&mut db, &files, &folder.join("without"), &log)
        .await
        .unwrap();
    let manifest = std::fs::read_to_string(folder.join("without/manifest")).unwrap();
    assert!(!manifest.contains("psyche_backend"));

    let store = Arc::new(
        PgStore::open(source_db.clone(), "one", &Restored)
            .await
            .unwrap(),
    );
    let other = PgStore::open(source_db.clone(), "two", &Restored)
        .await
        .unwrap();
    other.commit(vec![change("a", 0, Some("1"))]).await.unwrap();
    seat.register_source(&source("letter")).await.unwrap();
    tie(&store, "direct", 1, number, "letter").await.unwrap();
    for (id, act) in [("direct", 1), ("free", 2)] {
        fill(&store, id, act).await;
    }
    let ledger = Deliveries::new(store.as_ref());
    ledger.enqueue("later", &message("4"), NOW).await.unwrap();
    let attempt = ledger.claim("later", NOW).await.unwrap();
    let wait = Sent::Refused {
        reason: "busy".into(),
        retry_after_ms: Some(1 << 50),
    };
    ledger
        .settle("later", attempt.number, wait, NOW)
        .await
        .unwrap();
    // A yes and a no of the person.
    for (act, allow) in [(3, true), (4, false)] {
        let relay = relay(&store);
        let card = relay.ask(&question(act), NOW).await.unwrap();
        let vote = Vote::new(&card, allow, "phone", "ann").signed(&KEY);
        relay.decide(&vote, NOW).await.unwrap();
    }
    plan.capture(&mut db, &files, &folder.join("with"), &log)
        .await
        .unwrap();
    plan.verify(&folder.join("with"), &log).await.unwrap();

    // A scheduled run finds the same tables, and a cleared copy holds none of them.
    let (root, one) = (folder.join("sets"), std::num::NonZeroU64::MIN);
    std::fs::create_dir(&root).unwrap();
    let keep = std::num::NonZeroUsize::MIN;
    let mut sets = Backups::open(&root, plan.clone(), log.clone(), one, keep).unwrap();
    let set = sets.run(&mut db, &files, true).await.unwrap().unwrap();
    assert!(root.join(set).join("psyche_backend.links.copy").exists());

    // The backup is older than all of this.
    seat.withdraw("letter").await.unwrap();
    ledger.claim("free-open", NOW).await.unwrap();
    plan.capture(&mut db, &files, &folder.join("after"), &log)
        .await
        .unwrap();

    restored(&target_db, folder, &plan, &log, "with").await;
    let db = connect(&target_db).await;
    db.batch_execute("SET psyche_backend.every_store='on'")
        .await
        .unwrap();
    let raw = db
        .query_one(
            "SELECT count(*) FILTER (WHERE body LIKE '%private words%' AND key LIKE '%direct%'),
                    (SELECT bool_and(relforcerowsecurity) FROM pg_class
                     WHERE relnamespace='psyche_backend'::regnamespace
                     AND relname IN ('rows','links','restored'))
             FROM psyche_backend.rows",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(raw.get::<_, i64>(0), 0, "withdrawn words");
    assert!(raw.get::<_, bool>(1), "the policies bind the owner again");

    // Two programs open the store at the same moment.
    let (store, second) = tokio::join!(
        PgStore::open(target_db.clone(), "one", &Restored),
        PgStore::open(target_db.clone(), "one", &Restored),
    );
    let (store, _second) = (Arc::new(store.unwrap()), second.unwrap());
    let ledger = Deliveries::new(store.as_ref());
    let open = ledger.open().await.unwrap();
    let ids: Vec<_> = open.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["free-flying", "free-open", "later"]);
    for delivery in &open {
        assert!(matches!(delivery.state, State::Uncertain { .. }));
        let claim = ledger.claim(&delivery.id, At(u64::MAX)).await;
        assert_eq!(claim, Err(Error::CheckFirst), "{}", delivery.id);
    }
    // Once the provider says that it is not there, it goes out.
    let attempts = open[1].attempts;
    ledger
        .resolve("free-open", attempts, Found::Absent, NOW)
        .await
        .unwrap();
    ledger.claim("free-open", NOW).await.unwrap();
    // Nothing polled since the backup, so the latest slots come, as the plan says.
    let clock = Clock::new(store.as_ref());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let now = At(u64::try_from(now).unwrap());
    let woken = clock.poll(now).await.unwrap();
    assert!(woken.fires.iter().all(|fire| fire.schedule == "free"));
    assert_eq!(woken.fires.len(), 1_000);
    assert_eq!(woken.skipped.len(), 1);
    assert!(clock.poll(now).await.unwrap().fires.is_empty());
    assert!(clock.next_wake().await.unwrap().unwrap() > now);
    // Every answer stays as it was given.
    let relay = relay(&store);
    // An open question comes back open.
    let asked = relay.card(&question(2).card_id()).await.unwrap().unwrap();
    assert_eq!(asked.ending, None);
    let allowed = relay.card(&question(3).card_id()).await.unwrap().unwrap();
    assert_eq!(allowed.ending, Some(Ending::Allowed));
    let denied = relay.card(&question(4).card_id()).await.unwrap().unwrap();
    assert_eq!(denied.ending, Some(Ending::Denied));
    // The source is still withdrawn here, and the other store has its rows.
    let words = message("private words");
    let again = ledger.enqueue("direct-open", &words, NOW).await;
    assert!(matches!(again, Err(Error::Invalid(_))));
    let other = PgStore::open(target_db.clone(), "two", &Restored)
        .await
        .unwrap();
    assert_eq!(other.scan("").await.unwrap().len(), 1);
    // Settled once. A later opening leaves what is under way alone.
    let reopened = PgStore::open(target_db.clone(), "one", &Restored)
        .await
        .unwrap();
    let flying = Deliveries::new(&reopened).get("free-open").await.unwrap();
    assert_eq!(flying.unwrap().state, State::Dispatching);

    // A backup without the records still restores, and never next to others.
    let mut full = connect(&target_db).await;
    let dest = folder.join("refused");
    let set = folder.join("without");
    assert!(plan.restore(&mut full, &set, &dest, &log).await.is_err());
    sets.clear(&mut full).await.unwrap();
    full.batch_execute("SET psyche_backend.every_store='on'")
        .await
        .unwrap();
    for table in ["rows", "links", "restored"] {
        let sql = format!("SELECT FROM psyche_backend.{table}");
        assert_eq!(full.execute(&sql, &[]).await.unwrap(), 0, "{table}");
    }
    let third = Lab::new().await;
    restored(&third.config, folder, &plan, &log, "without").await;
    // A backup from after the withdrawal keeps the IDs taken as well.
    let fourth = Lab::new().await;
    let sql = format!("ALTER DATABASE {} OWNER TO {owner}", fourth.database);
    lab.admin.batch_execute(&sql).await.unwrap();
    let mut fourth_db = fourth.config.clone();
    fourth_db.user(&owner);
    restored(&fourth_db, folder, &plan, &log, "after").await;
    let store = PgStore::open(fourth_db, "one", &Restored).await.unwrap();
    let ledger = Deliveries::new(&store);
    assert!(ledger.get("free-open").await.unwrap().is_some());
    let again = ledger.enqueue("direct-open", &words, NOW).await;
    assert!(matches!(again, Err(Error::Invalid(_))));
    // New links to a withdrawn source are refused again, too.
    let tied = store.made_from(Subject::Delivery("new"), number, "letter");
    assert!(matches!(tied.await, Err(RowError::Invalid(_))));
    drop(store);
    fourth.close().await;
    drop((seat, full, db, other, reopened));
    third.close().await;
    target.close().await;
    lab.end(&[&owner]).await;
}

/// A messenger that cannot say what it has, as most of them.
#[derive(Default)]
struct Post {
    arrived: Mutex<Vec<String>>,
    /// What it says instead of taking a message.
    trouble: Mutex<Option<Sent>>,
}

impl Sends for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let trouble = self.trouble.lock().unwrap().clone();
            if !matches!(trouble, Some(Sent::Refused { .. })) {
                self.arrived.lock().unwrap().push(id.into());
            }
            trouble.unwrap_or_else(|| Sent::Delivered(receipt(id)))
        })
    }
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

fn receipt(id: &str) -> Receipt {
    Receipt {
        message: format!("post-{id}"),
        at_ms: 7,
    }
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_restore_takes_back_the_records_and_not_what_was_sent() {
    let (lab, target) = (Lab::new().await, Lab::new().await);
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let log = Ledger::create(folder).unwrap();
    let plan = Plan::new(&[]).unwrap();
    let files = LargeFiles::built_in(folder.join("files"));
    drop(
        PostgresSeat::open(lab.config.clone(), "main")
            .await
            .unwrap(),
    );
    let mut db = connect(&lab.config).await;
    log.enroll(&mut db).await.unwrap();
    let open = async |config: &Config| {
        let ledger = log.clone();
        let store = PgStore::open_with_ledger(config.clone(), "one", &Restored, ledger).await;
        Arc::new(store.unwrap())
    };
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();

    let store = open(&lab.config).await;
    let ledger = Deliveries::new(store.as_ref());
    for id in ["morning", "lost", "never", "refused", "busy"] {
        ledger.enqueue(id, &message(id), NOW).await.unwrap();
    }
    let asking = relay(&store);
    let card = asking.ask(&question(1), NOW).await.unwrap();
    let set = folder.join("set");
    plan.capture(&mut db, &files, &set, &log).await.unwrap();

    // All of this happens after the backup.
    channels.deliver(&*store, "morning", &|| NOW).await.unwrap();
    let refusal = |retry_after_ms| Sent::Refused {
        reason: "not now".into(),
        retry_after_ms,
    };
    let lost = Sent::Unknown {
        reason: "no answer".into(),
    };
    for (id, answer) in [
        ("lost", lost),
        ("refused", refusal(None)),
        ("busy", refusal(Some(60_000))),
    ] {
        *post.trouble.lock().unwrap() = Some(answer);
        channels.deliver(&*store, id, &|| NOW).await.unwrap();
    }
    *post.trouble.lock().unwrap() = None;
    let due = NOW.0 + 60_000;
    let yes = Vote::new(&card, true, "phone", "ann").signed(&KEY);
    asking.decide(&yes, NOW).await.unwrap();
    ledger.enqueue("mail", &message("4"), NOW).await.unwrap();
    channels.deliver(&*store, "mail", &|| NOW).await.unwrap();
    // The program ends right before the messenger gets this one.
    ledger.enqueue("stopped", &message("5"), NOW).await.unwrap();
    ledger.claim("stopped", NOW).await.unwrap();
    assert_eq!(*post.arrived.lock().unwrap(), ["morning", "lost", "mail"]);
    drop((asking, store));

    PostgresSeat::prepare(target.config.clone()).await.unwrap();
    let mut restored = connect(&target.config).await;
    plan.restore(&mut restored, &set, &folder.join("restored"), &log)
        .await
        .unwrap();
    let store = open(&target.config).await;
    let ledger = Deliveries::new(store.as_ref());
    let state = async |id: &str| ledger.get(id).await.unwrap().unwrap().state;
    // The words and the card are those of the backup. What was sent is not.
    let lost = ledger.get("lost").await.unwrap().unwrap();
    assert_eq!(lost.message, Some(message("lost")));
    assert!(matches!(lost.state, State::Uncertain { .. }));
    assert_eq!(state("morning").await, State::Delivered(receipt("morning")));
    assert_eq!(state("never").await, State::Planned);
    let refused = state("refused").await;
    assert!(matches!(refused, State::Failed { retry_ms: None, .. }));
    let busy = state("busy").await;
    assert!(matches!(busy, State::Failed { retry_ms: Some(at), .. } if at == due));

    // The card is open again, and another yes asks for the same mail.
    let asking = relay(&store);
    let card = asking.card(&card.id).await.unwrap().unwrap();
    assert_eq!(card.ending, None);
    let yes = Vote::new(&card, true, "phone", "ann").signed(&KEY);
    asking.decide(&yes, NOW).await.unwrap();
    for (id, text) in [("mail", "4"), ("stopped", "5"), ("fresh", "4")] {
        ledger.enqueue(id, &message(text), NOW).await.unwrap();
    }
    for id in [
        "morning", "lost", "never", "mail", "stopped", "fresh", "refused",
    ] {
        channels.deliver(&*store, id, &|| NOW).await.unwrap();
    }
    assert_eq!(state("refused").await, refused);
    for now in [NOW, At(due - 1)] {
        let early = channels.deliver(&*store, "busy", &|| now).await;
        assert_eq!(early, Err(Error::NotYet(due)));
    }
    assert_eq!(state("mail").await, State::Delivered(receipt("mail")));
    assert!(matches!(state("stopped").await, State::Uncertain { .. }));
    let arrived = || post.arrived.lock().unwrap().join(" ");
    assert_eq!(arrived(), "morning lost mail never fresh");

    let busy = channels
        .deliver(&*store, "busy", &|| At(due))
        .await
        .unwrap();
    assert_eq!(busy.state, State::Delivered(receipt("busy")));
    assert_eq!(arrived(), "morning lost mail never fresh busy");

    // Only a person's word sends one again, as an attempt of its own.
    ledger.accept_duplicate("lost", NOW).await.unwrap();
    channels.deliver(&*store, "lost", &|| NOW).await.unwrap();
    assert_eq!(arrived(), "morning lost mail never fresh busy lost");
    let key = LedgerAttempts::new(log.clone(), "one").key("lost");
    let attempts = log.attempts(&key).unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[&1], Stage::Uncertain);
    assert!(matches!(attempts[&2], Stage::Delivered(_)));
    drop((asking, store, db, restored));
    target.close().await;
    lab.close().await;
}
