// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use common::{client, config, name};
use psyche_outlets::commit::RecordReader;
use psyche_outlets::seat::SessionSeat;
use psyche_seat_pg::PostgresSeat;
use psyche_types::SourceRef;
use tokio::time::{Duration, timeout};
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
    // Clean up even when an assertion in the test fails.
    let result = tokio::spawn(test(db, cfg)).await;
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
    result.unwrap();
}

async fn seed_v2(db: &Client) {
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_seat;
         CREATE TABLE psyche_seat.migrations (version integer PRIMARY KEY);",
        include_str!("../../storage/migrations/seat/001.sql"),
        include_str!("../../storage/migrations/seat/002.sql"),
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
        seed_v2(&db).await;
        let seat = PostgresSeat::open(cfg, "journal")
            .await
            .unwrap()
            .with_withdrawal_log(|_, _, _| panic!("unenrolled seat logged a withdrawal"));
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
async fn prepare_creates_an_empty_schema_with_one_optional_ledger() {
    isolated(|db, cfg| async move {
        PostgresSeat::prepare(cfg.clone()).await.unwrap();
        for table in ["seats", "journals", "recovery"] {
            let sql = format!("SELECT 1 FROM psyche_seat.{table}");
            assert!(db.query(&sql, &[]).await.unwrap().is_empty());
        }
        let bind = "INSERT INTO psyche_seat.recovery(ledger) VALUES(gen_random_uuid())";
        db.execute(bind, &[]).await.unwrap();
        assert!(PostgresSeat::prepare(cfg).await.is_err());
        assert!(db.execute(bind, &[]).await.is_err());
        assert!(
            db.execute(
                "INSERT INTO psyche_seat.recovery VALUES(false,gen_random_uuid())",
                &[]
            )
            .await
            .is_err()
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn enrollment_blocks_unlogged_withdrawal_on_an_existing_handle() {
    isolated(|mut db, cfg| async move {
        seed_v2(&db).await;
        let seat = PostgresSeat::open(cfg.clone(), "journal").await.unwrap();
        assert!(PostgresSeat::prepare(cfg).await.is_err());
        let before = metadata(&db).await;
        let enrollment = db.transaction().await.unwrap();
        enrollment
            .batch_execute(
                "LOCK TABLE psyche_seat.recovery IN ACCESS EXCLUSIVE MODE;
                 INSERT INTO psyche_seat.recovery(ledger) VALUES (gen_random_uuid())",
            )
            .await
            .unwrap();
        let (result, ()) = tokio::join!(seat.withdraw("record:2"), async {
            timeout(Duration::from_secs(3), async {
                while enrollment
                    .query_opt(
                        "SELECT 1 FROM pg_locks l JOIN pg_database d ON d.oid=l.database
                         WHERE d.datname=current_database() AND NOT l.granted
                         AND l.relation='psyche_seat.recovery'::regclass AND l.mode='AccessShareLock'",
                        &[],
                    )
                    .await
                    .unwrap()
                    .is_none()
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("withdrawal did not wait for enrollment");
            // The withdrawing handle must not hold the seat while waiting for recovery.
            enrollment
                .batch_execute("SELECT id FROM psyche_seat.seats FOR UPDATE NOWAIT")
                .await
                .unwrap();
            enrollment.commit().await.unwrap();
        });
        assert!(result.is_err());
        check_state(&db, &before, false, false).await;
        assert!(seat.withdraw("private source").await.is_err());
        check_state(&db, &before, false, false).await;

        let seat = seat.with_withdrawal_log(|_, _, _| Err(std::io::Error::other("private path")));
        let err = seat.withdraw_source("record:2").await.unwrap_err();
        assert!(!err.0.contains("private path"));
        check_state(&db, &before, false, false).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn logged_roots_precede_commit_and_distinguish_named_and_application_seats() {
    isolated(|db, cfg| async move {
        seed_v2(&db).await;
        let named = PostgresSeat::open(cfg.clone(), "journal").await.unwrap();
        let reader = PostgresSeat::open(cfg.clone(), "journal").await.unwrap();
        let ledger: String = db
            .query_one(
                "INSERT INTO psyche_seat.recovery(ledger)
                 VALUES(gen_random_uuid()) RETURNING ledger::text",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let before = metadata(&db).await;
        let (send, mut logs) = tokio::sync::mpsc::unbounded_channel();
        let log = move |ledger: &str, seat: &str, root: &str| {
            send.send((ledger.to_owned(), seat.to_owned(), root.to_owned()))
                .unwrap();
            Ok(())
        };
        let named_log = log.clone();
        let named = named.with_withdrawal_log(move |ledger, seat, root| {
            // An independent connection can still see the pre-commit state.
            let falls = tokio::runtime::Handle::current()
                .block_on(reader.fallen_since(0, 1))
                .unwrap();
            assert!(falls.is_empty());
            named_log(ledger, seat, root)
        });
        named.withdraw_source("record:2").await.unwrap();
        assert_eq!(
            logs.try_recv().unwrap(),
            (ledger.clone(), "journal".into(), "record:2".into())
        );
        check_state(&db, &before, true, true).await;

        let app = PostgresSeat::open_journal(cfg, None)
            .await
            .unwrap()
            .with_withdrawal_log(log);
        let name = app.journal().unwrap().id.clone();
        for _ in 0..2 {
            app.withdraw("outside").await.unwrap();
            assert_eq!(
                logs.try_recv().unwrap(),
                (ledger.clone(), name.clone(), "outside".into())
            );
        }
        assert_eq!(app.fallen_since(0, 10).await.unwrap().len(), 1);
        assert!(logs.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn opening_v2_erases_bodies_already_fallen() {
    isolated(|db, cfg| async move {
        seed_v2(&db).await;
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
        assert_eq!(versions.get::<_, Vec<i32>>(0), [1, 2, 3, 4, 5, 6, 7]);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn killed_withdrawal_client_leaves_an_atomic_journal() {
    use std::{env, os::unix::process::ExitStatusExt};
    use tokio::process::Command;

    if let Ok(database) = env::var("SEAT_ERASE_CHILD") {
        assert!(database.starts_with("erase_") && config().get_dbname() == Some(database.as_str()));
        let mut cfg = config();
        cfg.application_name("erase_child");
        let seat = PostgresSeat::open(cfg, "journal").await.unwrap();
        seat.withdraw("record:2").await.unwrap();
        return;
    }
    isolated(|db, cfg| async move {
        seed_v2(&db).await;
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

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn a_withdrawal_asks_for_a_checkpoint_and_needs_no_right_to_one() {
    isolated(|db, cfg| async move {
        seed_v2(&db).await;
        let seat = PostgresSeat::open(cfg.clone(), "journal").await.unwrap();
        // PostgreSQL needs no log from before this position for crash recovery.
        let redo =
            "SELECT pg_wal_lsn_diff(redo_lsn, $1::text::pg_lsn) > 0 FROM pg_control_checkpoint()";
        let written: String = db
            .query_one("SELECT pg_current_wal_lsn()::text", &[])
            .await
            .unwrap()
            .get(0);
        seat.withdraw("record:2").await.unwrap();
        timeout(Duration::from_secs(30), async {
            while !db
                .query_one(redo, &[&written])
                .await
                .unwrap()
                .get::<_, bool>(0)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("no checkpoint followed the withdrawal");
        check_dump(&db, true).await;

        // An external server may give the installation an ordinary owner only.
        drop(seat);
        let owner = name("plain_owner");
        let database = cfg.get_dbname().unwrap();
        db.batch_execute(&format!(
            "CREATE ROLE {owner} LOGIN NOSUPERUSER;
             DROP SCHEMA psyche_seat, psyche_product CASCADE;
             ALTER DATABASE {database} OWNER TO {owner}"
        ))
        .await
        .unwrap();
        let mut plain = cfg.clone();
        plain.user(&owner);
        let (login, driver) = plain.connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        let refused = login.batch_execute("CHECKPOINT").await.unwrap_err();
        assert_eq!(refused.code().unwrap().code(), "42501");
        let seat = PostgresSeat::open(plain, "journal").await.unwrap();
        seat.register_source(&SourceRef {
            id: "told".into(),
            revision: 1,
        })
        .await
        .unwrap();
        seat.withdraw("told").await.unwrap();
        let withdrawn: bool = db
            .query_one(
                "SELECT fallen IS NOT NULL FROM psyche_seat.sources WHERE id='told'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(withdrawn);
        drop((seat, login));
        db.batch_execute(&format!(
            "ALTER DATABASE {database} OWNER TO CURRENT_USER;
             DROP OWNED BY {owner}; DROP ROLE {owner}"
        ))
        .await
        .unwrap();
    })
    .await;
}
