// SPDX-License-Identifier: MIT
mod common;
use common::{client, config, name};
use psyche_outlets::commit::Commit;
use psyche_seat_pg::PostgresSeat;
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
    assert_eq!(row.get::<_, Vec<i32>>(0), [1, 2, 3, 4, 5, 6]);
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
