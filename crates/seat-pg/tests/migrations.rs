// SPDX-License-Identifier: AGPL-3.0-only
mod common;
use common::{client, config, name};
use psys_ledger_pg::{Journal, PostgresSeat};
use psys_outlets::commit::{Claimed, Commit, RecordReader, Step, StepKey};
use psys_types::{At, Owner};
use std::{env, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tokio_postgres::NoTls;

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn concurrent_first_open_and_future_version() {
    if env::var_os("SEAT_MIGRATION_CHILD").is_some() {
        println!("\nready");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line, "go\n");
        PostgresSeat::open(config(), "bootstrap").await.unwrap();
        return;
    }
    let admin = client().await;
    let database = name("migration");
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await
        .unwrap();
    let mut children = [(); 2].map(|_| {
        Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "concurrent_first_open_and_future_version",
                "--nocapture",
            ])
            .env("SEAT_MIGRATION_CHILD", "1")
            .env("PGDATABASE", &database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    });
    let mut readers = Vec::new();
    for child in &mut children {
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        while lines.next_line().await.unwrap().expect("child exited") != "ready" {}
        readers.push(lines);
    }
    for child in &mut children {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"go\n")
            .await
            .unwrap();
    }
    for mut child in children {
        assert!(child.wait().await.unwrap().success());
    }
    let mut cfg = config();
    cfg.dbname(&database);
    let (db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let row = db
        .query_one(
            "SELECT array_agg(version ORDER BY version) FROM psyche_seat.migrations",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Vec<i32>>(0), [1, 2, 3, 4, 5, 6, 7, 8]);
    let journal = PostgresSeat::open_journal(cfg.clone(), None).await.unwrap();
    let saved = journal.journal().unwrap().clone();
    assert!(PostgresSeat::open(cfg.clone(), &saved.id).await.is_err());
    assert!(
        PostgresSeat::open_journal(config(), Some(saved.clone()))
            .await
            .is_err()
    );
    let restored = PostgresSeat::open_journal(cfg.clone(), Some(saved.clone()))
        .await
        .unwrap();
    assert_eq!(journal.product_seat_id(), restored.product_seat_id());
    assert_eq!(journal.start("proof").await.unwrap(), 1);
    assert_eq!(restored.stop("proof").await.unwrap(), 2);
    db.execute(
        "UPDATE psyche_seat.journals SET token=gen_random_uuid()",
        &[],
    )
    .await
    .unwrap();
    assert!(
        PostgresSeat::open_journal(cfg.clone(), Some(saved))
            .await
            .is_err()
    );
    drop(journal);
    drop(restored);
    db.execute("INSERT INTO psyche_seat.migrations VALUES (999)", &[])
        .await
        .unwrap();
    let Err(e) = PostgresSeat::open(cfg, "bootstrap").await else {
        panic!("accepted newer schema")
    };
    assert!(e.0.contains("newer") && e.0.contains("999"), "{e:?}");
    drop(db);
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn populated_v4_journal_survives_upgrade_and_reopen() {
    let admin = client().await;
    let database = name("upgrade");
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await
        .unwrap();
    let mut cfg = config();
    cfg.dbname(&database);
    let result = tokio::spawn(check_upgrade(cfg)).await;
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
    result.unwrap();
}

async fn check_upgrade(cfg: tokio_postgres::Config) {
    let (db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_seat;
         CREATE TABLE psyche_seat.migrations(version integer PRIMARY KEY);",
        include_str!("../../storage/migrations/seat/001.sql"),
        include_str!("../../storage/migrations/seat/002.sql"),
        include_str!("../../storage/migrations/seat/003.sql"),
        include_str!("../../storage/migrations/seat/004.sql"),
        "INSERT INTO psyche_seat.migrations VALUES (1),(2),(3),(4);
         INSERT INTO psyche_seat.seats(name,fence,last_record) VALUES (gen_random_uuid()::text,1,1);
         INSERT INTO psyche_seat.journals(seat) VALUES (1);
         INSERT INTO psyche_seat.sources VALUES (1,'record:1',1,NULL);
         INSERT INTO psyche_seat.records VALUES
            (1,1,'mind','{pg,reader,agent}','step','note',1,'\"cafe\"','{}','{}');
         INSERT INTO psyche_seat.completions VALUES
            (1,'mind','{pg,reader,agent}','step',1,'{1}');"
    ))
    .await
    .unwrap();
    let row = db
        .query_one(
            "SELECT name,token::text FROM psyche_seat.seats JOIN psyche_seat.journals ON seat=id",
            &[],
        )
        .await
        .unwrap();
    let saved = Journal {
        id: row.get(0),
        token: row.get(1),
    };
    let step = Step {
        engine: "mind".into(),
        owner: Owner::new("pg", "reader", "agent").unwrap(),
        key: StepKey("step".into()),
        basis: vec![],
        seen: None,
    };
    for _ in 0..2 {
        let seat = PostgresSeat::open_journal(cfg.clone(), Some(saved.clone()))
            .await
            .unwrap();
        let records = seat.read("mind", &step.owner, 0, 10).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].seq, 1);
        assert_eq!(records[0].proposal.body.0, "\"cafe\"");
        assert!(matches!(
            seat.claim(step.clone(), At(2), 10, 3).await.unwrap(),
            Claimed::Already
        ));
        let row = db
            .query_one(
                "SELECT ARRAY(SELECT version FROM psyche_seat.migrations ORDER BY version),
                 (SELECT receipt FROM psyche_seat.completions),
                 NOT EXISTS (SELECT FROM psyche_seat.recovery)",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, Vec<i32>>(0), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(row.get::<_, Vec<i64>>(1), [1]);
        assert!(row.get::<_, bool>(2));
    }
    for (sql, reason) in [
        (
            "DELETE FROM psyche_seat.migrations WHERE version=3",
            "incomplete",
        ),
        ("INSERT INTO psyche_seat.migrations VALUES (3),(9)", "newer"),
    ] {
        db.batch_execute(sql).await.unwrap();
        let Err(err) = PostgresSeat::open_journal(cfg.clone(), Some(saved.clone())).await else {
            panic!("accepted {reason} schema");
        };
        assert!(err.0.contains(reason), "{err:?}");
    }
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn populated_v6_upgrade_keeps_sources_and_protects_new_memory() {
    let admin = client().await;
    let database = name("memory_upgrade");
    admin
        .batch_execute(&format!(
            "CREATE ROLE {database} LOGIN NOSUPERUSER NOBYPASSRLS"
        ))
        .await
        .unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {database} OWNER {database}"))
        .await
        .unwrap();
    // An external PostgreSQL may offer the installation no superuser.
    let mut cfg = config();
    cfg.dbname(&database).user(&database);
    let (db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_seat; CREATE TABLE psyche_seat.migrations(version integer PRIMARY KEY);",
        include_str!("../../storage/migrations/seat/001.sql"),
        include_str!("../../storage/migrations/seat/002.sql"),
        include_str!("../../storage/migrations/seat/003.sql"),
        include_str!("../../storage/migrations/seat/004.sql"),
        include_str!("../../storage/migrations/seat/005.sql"),
        include_str!("../../storage/migrations/seat/006.sql"),
        "INSERT INTO psyche_seat.migrations SELECT generate_series(1,6);
         INSERT INTO psyche_seat.seats(name) VALUES ('original');
         INSERT INTO psyche_seat.sources VALUES (1,'letter',3,NULL);"
    )).await.unwrap();
    for _ in 0..2 {
        let seat = PostgresSeat::open(cfg.clone(), "original").await.unwrap();
        assert_eq!(seat.product_seat_id(), 1);
        assert!(
            db.query_one(
                "SELECT relrowsecurity
            FROM pg_class WHERE oid='psyche_seat.memories'::regclass",
                &[]
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        );
        assert_eq!(
            db.query_one(
                "SELECT revision FROM psyche_seat.sources WHERE id='letter'",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
            3
        );
    }
    db.batch_execute(
        "INSERT INTO psyche_seat.memories VALUES
            (1,'a','shop','letter',3,true,true,'{}'),(1,'b','tax','letter',3,true,false,'{}');
         UPDATE psyche_seat.sources SET fallen=1 WHERE id='letter';
         SET row_security=off",
    )
    .await
    .unwrap();
    // Recovery reads with row_security off. Withdrawal reached both scopes.
    let erased: i64 = db
        .query_one(
            "SELECT count(*) FROM psyche_seat.memories WHERE payload IS NULL AND NOT working",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(erased, 2);
    drop(db);
    for sql in ["DROP DATABASE {} WITH (FORCE)", "DROP ROLE {}"] {
        admin
            .batch_execute(&sql.replace("{}", &database))
            .await
            .unwrap();
    }
}
