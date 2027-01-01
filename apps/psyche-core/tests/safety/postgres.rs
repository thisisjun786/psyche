// SPDX-License-Identifier: AGPL-3.0-only
use crate::conversation::{KEPT, PRIVATE};
use psys_ledger_pg::{PostgresSeat, local_config};
use psys_storage::recovery::{Plan, Role};
use std::env;
use tokio_postgres::{Client, NoTls};

pub struct Database {
    pub db: Client,
    pub url: String,
}

pub fn plan() -> Plan {
    Plan::new(&[
        ("app.chat", Role::Conversation),
        ("app.permissions", Role::Permission),
        ("app.work", Role::Unfinished),
        ("app.dates", Role::Schedule),
        ("app.embeddings", Role::Derived),
    ])
    .unwrap()
}

async fn connect(url: &str) -> Client {
    let (config, _) = local_config(url).unwrap();
    let (db, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db
}

async fn prepare(base: &str, name: &str) -> Database {
    // Override the database in either libpq notation without putting the
    // setting (which may contain a password) in argv or test diagnostics.
    let url = if base.starts_with("postgres://") || base.starts_with("postgresql://") {
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{base}{sep}dbname={name}")
    } else {
        format!("{base} dbname={name}")
    };
    let (config, _) = local_config(&url).unwrap();
    assert_eq!(config.get_dbname(), Some(name));
    PostgresSeat::prepare(config).await.unwrap();
    let db = connect(&url).await;
    db.batch_execute(
        "CREATE EXTENSION vector; CREATE SCHEMA app;
         CREATE TABLE app.chat(seat bigint, source text, words text);
         CREATE TABLE app.permissions(tool text, allowed boolean);
         CREATE TABLE app.work(id text);
         CREATE TABLE app.dates(due date);
         CREATE TABLE app.embeddings(seat bigint, source text, words text, embedding vector(2));",
    )
    .await
    .unwrap();
    Database { db, url }
}

pub async fn databases<F: Future<Output = ()> + Send + 'static>(
    test: impl FnOnce(Database, Database) -> F + Send + 'static,
) {
    let base = env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable local PostgreSQL 18");
    let admin = connect(&base).await;
    let version: i32 = admin
        .query_one("SELECT current_setting('server_version_num')::int", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(version / 10000, 18);
    let suffix: String = admin
        .query_one("SELECT replace(gen_random_uuid()::text, '-', '')", &[])
        .await
        .unwrap()
        .get(0);
    let source = format!("safety_source_{suffix}");
    let target = format!("safety_target_{suffix}");
    let mut created = Vec::new();
    for name in [&source, &target] {
        if let Err(error) = admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
        {
            for db in created {
                admin
                    .batch_execute(&format!("DROP DATABASE {db}"))
                    .await
                    .unwrap();
            }
            panic!("cannot create test database: {error}");
        }
        created.push(name.clone());
    }
    let result = tokio::spawn(async move {
        test(prepare(&base, &source).await, prepare(&base, &target).await).await;
    })
    .await;
    for name in created {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
    result.unwrap();
}

impl Database {
    pub async fn world(&self) -> String {
        self.db
            .query_one(
                "SELECT r::text FROM psyche_seat.records r
             WHERE engine='world' AND kind='life_gap' AND body<>''",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    }

    // A product exporting the CLI's two facts. Use their actual line and
    // record references so replay must traverse the Moirai dependency edge.
    pub async fn index(&self, approved: bool) {
        let count = self
            .db
            .execute(
                "INSERT INTO app.chat
             SELECT seat, parents[1], body::jsonb->'facts'->0->>'quote'
             FROM psyche_seat.records WHERE engine='moirai' AND kind='memory'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(count, 2);
        self.db
            .execute(
                "INSERT INTO app.embeddings
             SELECT seat,'record:'||seq,body::jsonb->'facts'->0->>'quote',
                  CASE WHEN position($1 in body)>0 THEN '[1,0]' ELSE '[0,1]' END::vector
             FROM psyche_seat.records WHERE engine='moirai' AND kind='memory'",
                &[&PRIVATE],
            )
            .await
            .unwrap();
        self.db
            .execute(
                "INSERT INTO app.permissions VALUES('delegate',$1)",
                &[&approved],
            )
            .await
            .unwrap();
    }

    pub async fn check(&self, present: bool, world: &str) {
        assert_eq!(self.world().await, world);
        let row = self
            .db
            .query_one(
                "SELECT count(*) FILTER (WHERE position($1 in body)>0),
                    count(*) FILTER (WHERE position($2 in body)>0)
             FROM psyche_seat.records",
                &[&PRIVATE, &KEPT],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, i64>(0), i64::from(present));
        assert_eq!(row.get::<_, i64>(1), 1);
        // A live product must recheck its projection against the seat.
        // After restore even a raw scan must return only survivors.
        let rows = self
            .db
            .query(
                "SELECT words FROM app.embeddings e JOIN psyche_seat.sources s
             ON s.seat=e.seat AND s.id=e.source WHERE s.fallen IS NULL
             ORDER BY embedding <-> '[1,0]'",
                &[],
            )
            .await
            .unwrap();
        let matches: Vec<&str> = rows.iter().map(|row| row.get(0)).collect();
        if present {
            assert_eq!(matches, [PRIVATE, KEPT]);
        } else {
            assert_eq!(matches, [KEPT]);
        }
    }

    pub async fn reject_late_copy(&self) {
        let error = self
            .db
            .execute(
                "INSERT INTO app.embeddings SELECT seat,id,'late copy','[1,0]'
             FROM psyche_seat.sources WHERE fallen IS NOT NULL LIMIT 1",
                &[],
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.as_db_error().unwrap().message(),
            "copy source unavailable"
        );
        self.check_archive_rows().await;
    }

    /// No conversation holds the withdrawn words any more.
    pub async fn check_conversations(&self) {
        let sql = "SELECT count(*) FROM psyche_session.lines WHERE body LIKE '%839271%'";
        assert_eq!(
            self.db.query_one(sql, &[]).await.unwrap().get::<_, i64>(0),
            0
        );
    }

    pub async fn check_archive_rows(&self) {
        let row = self
            .db
            .query_one(
                "SELECT (SELECT array_agg(words) FROM app.chat),
                    (SELECT array_agg(words ORDER BY embedding <-> '[1,0]') FROM app.embeddings),
                    (SELECT array_agg(embedding::text) FROM app.embeddings),
                    (SELECT allowed FROM app.permissions WHERE tool='delegate')",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, Vec<String>>(0), [KEPT]);
        assert_eq!(row.get::<_, Vec<String>>(1), [KEPT]);
        assert_eq!(row.get::<_, Vec<String>>(2), ["[0,1]"]);
        assert!(row.get::<_, bool>(3));
    }
}
