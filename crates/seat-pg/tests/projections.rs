// SPDX-License-Identifier: AGPL-3.0-only
//! The views of Lachesis and Clotho in PostgreSQL, against the ones in memory.
mod common;
use common::{client, config, name};
use psys_outlets::{
    At, BoxFuture,
    canon::{Contact, Event, Rule, RuleScope},
    commit::{Commit, Committed, Unsure},
    delivery::{Due, Judge, Message, Outcome, Sent, Spaces, Transport, hand_over},
    projection::{self, Mark, MemoryProjection, ProjectionStore, sync},
    projection_test::{EXPECTED, admitted, ledger, snapshot, stream, write},
    seat_test,
    stream::{EngineId, Scope},
};
use psys_seat_pg::{LedgerReceipts, PgProjection, PostgresSeat};
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Error, Ledger, Plan},
};
use psys_types::SourceRef;
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::runtime::Runtime;
use tokio_postgres::{Client, Config, NoTls};

const SCHEMAS: [&str; 2] = ["psyche_lachesis", "psyche_clotho"];

/// A database of its own, since these tests drop whole schemas.
struct Database {
    config: Config,
    name: String,
    runtime: Runtime,
}

impl Database {
    fn new() -> Self {
        let runtime = Runtime::new().unwrap();
        let name = name("projections");
        runtime
            .block_on(async {
                let sql = format!("CREATE DATABASE {name}");
                client().await.batch_execute(&sql).await
            })
            .unwrap();
        let mut config = config();
        config.dbname(&name);
        Self {
            config,
            name,
            runtime,
        }
    }

    fn client(&self) -> Client {
        self.runtime.block_on(async {
            let (client, driver) = self.config.connect(NoTls).await.unwrap();
            tokio::spawn(driver);
            client
        })
    }

    fn run(&self, sql: &str) {
        let db = self.client();
        self.runtime.block_on(db.batch_execute(sql)).unwrap();
    }

    fn seat(&self, name: &str) -> Bench<'_> {
        let seat = PostgresSeat::open(self.config.clone(), name);
        Bench {
            seat: self.runtime.block_on(seat).unwrap(),
            database: self,
        }
    }

    fn view(&self, seat: &Bench<'_>, engine: EngineId) -> PgProjection {
        let id = seat.seat.product_seat_id();
        let open = PgProjection::open(self.config.clone(), id, engine);
        self.runtime.block_on(open).unwrap()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.name);
        let _ = self
            .runtime
            .block_on(async { client().await.batch_execute(&sql).await });
    }
}

struct Bench<'a> {
    seat: PostgresSeat,
    database: &'a Database,
}

impl seat_test::Bench for Bench<'_> {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }
    fn reopen(&mut self) {
        unreachable!("this ledger is never reopened")
    }
    fn withdraw(&self, id: &str) {
        self.block(Box::pin(self.seat.withdraw(id))).unwrap();
    }
    fn put(&self, source: &SourceRef) {
        self.block(Box::pin(self.seat.register_source(source)))
            .unwrap();
    }
    fn block<T>(&self, f: BoxFuture<'_, T>) -> T {
        self.database.runtime.block_on(f)
    }
}

use EngineId::{Clotho, Lachesis};

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn postgres_and_memory_hold_the_same_rows_and_survive_a_dropped_schema() {
    let db = Database::new();
    let bench = db.seat("one");
    let open = || (db.view(&bench, Lachesis), db.view(&bench, Clotho));
    let (lachesis, clotho) = open();
    assert_eq!(ledger(&bench, &lachesis, &clotho), EXPECTED);
    let memory = [Lachesis, Clotho].map(MemoryProjection::new);
    assert_eq!(snapshot(&bench, &memory[0], &memory[1]), EXPECTED);
    // The words of the forgotten talk are in neither schema.
    let left: i64 = {
        let client = db.client();
        let sql = "SELECT count(*) FROM psyche_clotho.entries WHERE value LIKE '%tired%'";
        let row = db.runtime.block_on(client.query_one(sql, &[])).unwrap();
        row.get(0)
    };
    assert_eq!(left, 0);
    drop((lachesis, clotho));
    for schema in SCHEMAS {
        db.run(&format!("DROP SCHEMA {schema} CASCADE"));
    }
    let (lachesis, clotho) = open();
    assert_eq!(snapshot(&bench, &lachesis, &clotho), EXPECTED);
    // Two journals of one database never share a row.
    let other = db.seat("two");
    let views = [Lachesis, Clotho].map(|engine| db.view(&other, engine));
    assert_eq!(snapshot(&other, &views[0], &views[1]), "");
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn the_seat_refuses_what_a_projection_must_not_see() {
    let db = Database::new();
    assert_eq!(admitted(&db.seat("one")), Vec::<&str>::new());
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn one_engine_rebuilds_while_another_holds_its_own_locks() {
    let db = Database::new();
    let bench = db.seat("one");
    let (lachesis, clotho) = (db.view(&bench, Lachesis), db.view(&bench, Clotho));
    ledger(&bench, &lachesis, &clotho);
    db.run("DELETE FROM psyche_clotho.marks");
    // A rebuild of Lachesis in another process, stopped in the middle.
    let mut slow = db.client();
    let village = stream(Scope::Space { space: "village" });
    let mara = stream(Scope::Conversation { agent: "mara" });
    db.runtime.block_on(async {
        let held = slow.transaction().await.unwrap();
        held.batch_execute(
            "SELECT pg_advisory_xact_lock(1886615920, 1);
             LOCK TABLE psyche_lachesis.marks, psyche_lachesis.entries IN ACCESS EXCLUSIVE MODE",
        )
        .await
        .unwrap();
        let rebuilt = tokio::time::timeout(Duration::from_secs(2), async {
            // Opening it again installs nothing and waits for nobody either.
            let id = bench.seat.product_seat_id();
            let clotho = PgProjection::open(db.config.clone(), id, Clotho).await?;
            sync(&bench.seat, &clotho, &village).await?;
            projection::life_setting(&clotho, &village).await
        });
        assert!(rebuilt.await.unwrap().unwrap().is_some());
        assert!(sync(&bench.seat, &lachesis, &mara).await.is_err());
        held.rollback().await.unwrap();
        sync(&bench.seat, &lachesis, &mara).await.unwrap();
    });
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn a_plain_login_reads_only_the_stream_it_named() {
    let db = Database::new();
    let bench = db.seat("one");
    let views = [Lachesis, Clotho].map(|engine| db.view(&bench, engine));
    ledger(&bench, &views[0], &views[1]);
    let role = name("reader");
    let client = db.client();
    db.runtime.block_on(async {
        let sql = format!(
            "CREATE ROLE {role}; GRANT USAGE ON SCHEMA psyche_lachesis TO {role};
             GRANT SELECT ON ALL TABLES IN SCHEMA psyche_lachesis TO {role}; SET ROLE {role}"
        );
        client.batch_execute(&sql).await.unwrap();
        let count = "SELECT count(*) FROM psyche_lachesis.entries";
        let hidden: i64 = client.query_one(count, &[]).await.unwrap().get(0);
        assert_eq!(hidden, 0);
        let sql = "SELECT set_config('psyche_lachesis.seat', '1', false),
             set_config('psyche_lachesis.stream', encode(sha256(convert_to(
               array_to_json(ARRAY['app','user','@project:harbor'])::text, 'UTF8')), 'hex'), false)";
        client.query_one(sql, &[]).await.unwrap();
        let own: i64 = client.query_one(count, &[]).await.unwrap().get(0);
        assert_eq!(own, 2);
        let sql = format!("RESET ROLE; DROP OWNED BY {role}; DROP ROLE {role}");
        client.batch_execute(&sql).await.unwrap();
    });
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn two_processes_bring_one_stream_up_to_date_together() {
    let db = Database::new();
    let bench = db.seat("one");
    let harbor = stream(Scope::Project { project: "harbor" });
    let views = [(); 2].map(|()| db.view(&bench, Lachesis));
    db.runtime
        .block_on(bench.seat.start(Lachesis.name()))
        .unwrap();
    for version in 1..=20 {
        let rule = Event::Rule(Rule {
            id: "commits".into(),
            version,
            scope: RuleScope::Project,
            text: format!("wording {version}"),
            basis: vec![],
        });
        let rows = vec![rule.proposal(At(version))];
        write(
            &bench,
            Lachesis.name(),
            &harbor,
            &format!("{version}"),
            rows,
        );
        let seat = &bench.seat;
        let (a, b) = db.runtime.block_on(async {
            tokio::join!(
                sync(seat, &views[0], &harbor),
                sync(seat, &views[1], &harbor)
            )
        });
        assert_eq!(a.unwrap(), b.unwrap());
        for view in &views {
            let rules = db.runtime.block_on(projection::rules(view, &harbor));
            assert_eq!(rules.unwrap()[0].1.version, version);
        }
    }
}

struct Never;
impl Judge for Never {
    fn check_in<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Message>, Unsure>> {
        panic!("nobody judges a promise")
    }
}
impl Spaces for Never {
    fn tick<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        panic!("a promise belongs to no space")
    }
}

#[derive(Default)]
struct Messenger(AtomicUsize);
impl Transport for Messenger {
    fn send(&self, _: &Message) -> io::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn promise() -> Due {
    Due::Promise(Message {
        id: "report-friday".into(),
        to: "rin".into(),
        text: "The report is ready".into(),
    })
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn an_older_backup_restores_every_view_and_sends_no_promise_twice() {
    let db = Database::new();
    let target = Database::new();
    let bench = db.seat("one");
    let views = [Lachesis, Clotho].map(|engine| db.view(&bench, engine));
    assert_eq!(ledger(&bench, &views[0], &views[1]), EXPECTED);
    // Atropos's view under its current and its former name, both unknown to the seat.
    db.run(
        "CREATE SCHEMA psyche_atropos; CREATE TABLE psyche_atropos.docs (owner text);
         CREATE SCHEMA psyche_recall; CREATE TABLE psyche_recall.docs (owner text)",
    );
    let dir = tempfile::tempdir().unwrap();
    let log = Ledger::create(dir.path()).unwrap();
    let files = LargeFiles::built_in(dir.path().join("files"));
    let plan = Plan::new(&[]).unwrap();
    let (set, dest) = (dir.path().join("set"), dir.path().join("restored"));
    let mut source = db.client();
    db.runtime
        .block_on(async {
            log.enroll(&mut source).await?;
            plan.check_registration(&mut source).await?;
            plan.capture(&mut source, &files, &set, &log).await
        })
        .unwrap();

    // After the backup the promise goes out and the seat records it.
    let receipts = LedgerReceipts(log.clone());
    let messenger = Messenger::default();
    let hand = |receipts: &LedgerReceipts| {
        let sent = hand_over(promise(), &Never, &Never, receipts, &messenger);
        db.runtime.block_on(sent)
    };
    assert_eq!(hand(&receipts).unwrap(), Outcome::Message(Sent::Now));
    let contact = Event::Contact(Contact {
        id: "report-friday".into(),
    });
    let reached = stream(Scope::Contact);
    let rows = vec![contact.proposal(At(9_000))];
    let done = write(&bench, Lachesis.name(), &reached, "friday", rows);
    assert!(matches!(done, Committed::Written(_)));

    // The target was used before. Its old rows must not outlive the restore.
    let stale = target.seat("stale");
    for engine in [Lachesis, Clotho] {
        let view = target.view(&stale, engine);
        assert_eq!(view.engine(), engine);
    }
    target.run(
        "TRUNCATE psyche_seat.seats RESTART IDENTITY CASCADE;
         INSERT INTO psyche_lachesis.marks VALUES (1, sha256('x'), 99, 99);
         INSERT INTO psyche_lachesis.entries VALUES (1, sha256('x'), 'rules', 'old', '{}');
         CREATE SCHEMA psyche_recall; CREATE TABLE psyche_recall.docs (owner text)",
    );
    drop(stale);
    let mut client = target.client();
    let restore = plan.restore(&mut client, &set, &dest, &log);
    let review = target.runtime.block_on(restore).unwrap();
    let sql = "SELECT count(*) FROM pg_namespace
               WHERE nspname = ANY(ARRAY['psyche_recall','psyche_atropos','psyche_lachesis','psyche_clotho'])";
    let count = target.runtime.block_on(client.query_one(sql, &[])).unwrap();
    assert_eq!(count.get::<_, i64>(0), 0);

    let restored = target.seat("one");
    let views = [Lachesis, Clotho].map(|engine| target.view(&restored, engine));
    assert_eq!(snapshot(&restored, &views[0], &views[1]), EXPECTED);
    // The restored seat has forgotten that the promise was kept.
    let contacts = projection::contacts(&views[0], &reached, At(9_000));
    assert_eq!(target.runtime.block_on(contacts).unwrap(), 0);
    // First the person reviews the restore. Until then nothing goes out.
    assert!(hand(&receipts).is_err());
    log.confirm(review).unwrap();
    assert_eq!(hand(&receipts).unwrap(), Outcome::Message(Sent::Before));
    let reopened = Ledger::open(dir.path(), log.checkpoint().unwrap()).unwrap();
    let after_restart = hand(&LedgerReceipts(reopened)).unwrap();
    assert_eq!(after_restart, Outcome::Message(Sent::Before));
    assert_eq!(messenger.0.load(Ordering::SeqCst), 1);
    assert!(matches!(
        log.dispatch("unrelated", || Err::<(), _>(io::Error::other("cut"))),
        Err(Error::Io(_))
    ));
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn a_newer_view_is_left_alone() {
    let db = Database::new();
    let bench = db.seat("one");
    let view = db.view(&bench, Lachesis);
    let owner = stream(Scope::Contact);
    assert_eq!(
        db.runtime.block_on(view.mark(&owner)).unwrap(),
        Mark::default()
    );
    db.run("INSERT INTO psyche_lachesis.migrations VALUES (2)");
    let id = bench.seat.product_seat_id();
    let open = PgProjection::open(db.config.clone(), id, Lachesis);
    assert!(db.runtime.block_on(open).is_err());
    let open = PgProjection::open(db.config.clone(), id, EngineId::Atropos);
    assert!(db.runtime.block_on(open).is_err());
}
