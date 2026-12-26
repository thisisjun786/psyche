// SPDX-License-Identifier: MIT
mod common;

use common::{client, config, name};
use psyche_seat_pg::PostgresSeat;
use tokio_postgres::{Client, Config, NoTls};

const BODIES: [&str; 4] = [
    "standingParent749",
    "withdrawnRoot521",
    "standingSibling218",
    "withdrawnLeaf638",
];

async fn isolated<F: Future<Output = ()> + Send + 'static>(test: impl FnOnce(Client, Config) -> F) {
    let admin = client().await;
    let database = name("erase");
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await
        .unwrap();
    let mut cfg = config();
    cfg.dbname(&database);
    let (db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_seat;
         CREATE TABLE psyche_seat.migrations (version integer PRIMARY KEY);",
        include_str!("../migrations/001.sql"),
        include_str!("../migrations/002.sql"),
        "INSERT INTO psyche_seat.migrations VALUES (1),(2);
         INSERT INTO psyche_seat.seats(name,fence,last_record) VALUES ('journal',4,4);
         INSERT INTO psyche_seat.engines VALUES (1,'writer',1,true);
         INSERT INTO psyche_seat.sources
           SELECT 1,'record:'||n,1,NULL FROM generate_series(1,4) n;
         INSERT INTO psyche_seat.completions
           SELECT 1,'writer','{pg,reader,agent}','step'||n,n,ARRAY[n]
           FROM generate_series(1,4) n;"
    ))
    .await
    .unwrap();
    db.execute(
        "INSERT INTO psyche_seat.records
         SELECT 1,n,'writer','{pg,reader,agent}','step'||n,'note',100+n,body,
                CASE WHEN n=1 THEN '{}'::text[] ELSE ARRAY['record:'||parent] END,
                CASE WHEN n=1 THEN '{}'::bigint[] ELSE ARRAY[1::bigint] END
         FROM unnest($1::text[], ARRAY[0,1,1,2]) WITH ORDINALITY AS x(body,parent,n)",
        &[&&BODIES[..]],
    )
    .await
    .unwrap();
    db.batch_execute(
        "INSERT INTO psyche_seat.edges VALUES
         (1,'record:1',2),(1,'record:1',3),(1,'record:2',4)",
    )
    .await
    .unwrap();
    // Clean up even when an assertion in the test fails.
    let result = tokio::spawn(test(db, cfg)).await;
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
    result.unwrap();
}

// Use plain alphanumeric markers so JSON escaping cannot conceal a match.
// Never print the dump, even on failure.
async fn check_dump(db: &Client, erased: bool) {
    let tables = db
        .query(
            "SELECT quote_ident(tablename) FROM pg_tables WHERE schemaname='psyche_seat'",
            &[],
        )
        .await
        .unwrap();
    let mut found = [false; 4];
    for table in tables {
        let table: String = table.get(0);
        let sql = format!("SELECT row_to_json(r)::text FROM psyche_seat.{table} r");
        for row in db.query(&sql, &[]).await.unwrap() {
            let json: &str = row.get(0);
            for (seen, marker) in found.iter_mut().zip(BODIES) {
                *seen |= json.contains(marker);
            }
        }
    }
    assert_eq!(found, [true, !erased, true, !erased]);
}

// Compare every column of the original journal except the three checked
// separately below. Preserve duplicates as well as order-independent equality.
async fn metadata(db: &Client) -> Vec<String> {
    let mut snapshot = Vec::new();
    for (table, omit) in [
        ("seats", "last_fall"),
        ("records", "body"),
        ("sources", "fallen"),
        ("edges", ""),
        ("completions", ""),
        ("engines", ""),
        ("attempts", ""),
        ("streaks", ""),
    ] {
        let sql =
            format!("SELECT (to_jsonb(r) - $1::text)::text FROM psyche_seat.{table} r ORDER BY 1");
        snapshot.push(table.to_owned());
        for row in db.query(&sql, &[&omit]).await.unwrap() {
            snapshot.push(row.get(0));
        }
    }
    snapshot
}

async fn check_state(db: &Client, before: &[String], fallen: bool, erased: bool) {
    check_dump(db, erased).await;
    assert!(metadata(db).await == before, "journal metadata changed");
    let row = db
        .query_one(
            "SELECT last_fall,
               (SELECT array_agg(fallen ORDER BY id) FROM psyche_seat.sources),
               (SELECT array_agg(body ORDER BY seq) FROM psyche_seat.records)
             FROM psyche_seat.seats",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i64>(0), if fallen { 2 } else { 0 });
    let falls = row.get::<_, Vec<Option<i64>>>(1);
    assert_eq!(
        falls,
        if fallen {
            [None, Some(1), None, Some(2)]
        } else {
            [None; 4]
        }
    );
    let mut expected = BODIES;
    if erased {
        expected[1] = "";
        expected[3] = "";
    }
    assert!(row.get::<_, Vec<String>>(2) == expected, "incorrect bodies");
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn withdrawal_erases_only_the_root_and_descendants() {
    isolated(|db, cfg| async move {
        let seat = PostgresSeat::open(cfg, "journal").await.unwrap();
        let before = metadata(&db).await;
        check_state(&db, &before, false, false).await;
        for _ in 0..2 {
            seat.withdraw("record:2").await.unwrap();
            check_state(&db, &before, true, true).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn opening_v2_erases_bodies_already_fallen() {
    isolated(|db, cfg| async move {
        db.batch_execute(
            "UPDATE psyche_seat.sources SET fallen=1 WHERE id='record:2';
             UPDATE psyche_seat.sources SET fallen=2 WHERE id='record:4';
             UPDATE psyche_seat.seats SET last_fall=2",
        )
        .await
        .unwrap();
        let before = metadata(&db).await;
        check_state(&db, &before, true, false).await;
        PostgresSeat::open(cfg, "journal").await.unwrap();
        check_state(&db, &before, true, true).await;
        let versions = db
            .query_one(
                "SELECT array_agg(version ORDER BY version) FROM psyche_seat.migrations",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(versions.get::<_, Vec<i32>>(0), [1, 2, 3, 4]);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn killed_withdrawal_client_leaves_an_atomic_journal() {
    use std::{env, os::unix::process::ExitStatusExt};
    use tokio::{
        process::Command,
        time::{Duration, timeout},
    };

    if let Ok(database) = env::var("SEAT_ERASE_CHILD") {
        assert!(database.starts_with("erase_") && config().get_dbname() == Some(database.as_str()));
        let mut cfg = config();
        cfg.application_name("erase_child");
        let seat = PostgresSeat::open(cfg, "journal").await.unwrap();
        seat.withdraw("record:2").await.unwrap();
        return;
    }
    isolated(|db, cfg| async move {
        let seat = PostgresSeat::open(cfg.clone(), "journal").await.unwrap();
        let before = metadata(&db).await;
        db.batch_execute(
            "CREATE FUNCTION psyche_seat.pause_fall() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(72192,1);
                 RETURN NULL;
             END; $$;
             CREATE CONSTRAINT TRIGGER pause_fall AFTER UPDATE ON psyche_seat.seats
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (OLD.last_fall<>NEW.last_fall)
             EXECUTE FUNCTION psyche_seat.pause_fall();
             SELECT pg_advisory_lock(72192,1)",
        )
        .await
        .unwrap();
        let database = cfg.get_dbname().unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "killed_withdrawal_client_leaves_an_atomic_journal",
            ])
            .env("PGDATABASE", database)
            .env("SEAT_ERASE_CHILD", database)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(Duration::from_secs(15), async {
            let pid: i32 = loop {
                if let Some(row) = db
                    .query_opt(
                        "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
                         AND application_name='erase_child' AND query LIKE 'COMMIT%'
                         AND pg_backend_pid()=ANY(pg_blocking_pids(pid))",
                        &[],
                    )
                    .await
                    .unwrap()
                {
                    break row.get(0);
                }
                assert!(child.try_wait().unwrap().is_none(), "client exited early");
                tokio::task::yield_now().await;
            };
            child.start_kill().unwrap();
            assert_eq!(child.wait().await.unwrap().signal(), Some(9));
            db.batch_execute("SELECT pg_advisory_unlock(72192,1)")
                .await
                .unwrap();
            while db
                .query_opt("SELECT 1 FROM pg_stat_activity WHERE pid=$1", &[&pid])
                .await
                .unwrap()
                .is_some()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("withdrawal did not reach COMMIT and settle");

        // Losing the client does not tell us whether PostgreSQL committed.
        // Inspect the settled state before a retry could repair a partial write.
        let committed = db
            .query_one("SELECT last_fall<>0 FROM psyche_seat.seats", &[])
            .await
            .unwrap()
            .get(0);
        check_state(&db, &before, committed, committed).await;
        seat.withdraw("record:2").await.unwrap();
        check_state(&db, &before, true, true).await;
    })
    .await;
}
