// SPDX-License-Identifier: MIT
use psyche_storage::{
    http_client,
    links::{Link, Neo4j, RebuildError, Scope, Source},
};
use std::env;
use tokio_postgres::{Client, Config, NoTls};
use uuid::Uuid;

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

#[tokio::test]
#[ignore = "requires PostgreSQL with CREATEDB and an isolated PSYCHE_TEST_NEO4J_QUERY_URL"]
async fn offline_rebuild_and_withdrawal() {
    let mut cfg = Config::new();
    cfg.host(env::var("PGHOST").unwrap())
        .port(env::var("PGPORT").unwrap().parse().unwrap())
        .user(env::var("PGUSER").unwrap())
        .dbname(env::var("PGDATABASE").unwrap());
    if let Ok(password) = env::var("PGPASSWORD") {
        cfg.password(password);
    }
    let admin = connect(&cfg).await;
    let name = format!("psyche_links_{}", Uuid::new_v4().simple());
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    cfg.dbname(&name);
    let result = tokio::spawn(async move { exercise(connect(&cfg).await).await }).await;
    admin
        .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
    result.unwrap();
}

async fn exercise(mut db: Client) {
    db.batch_execute(concat!(
        "CREATE SCHEMA psyche_seat;",
        include_str!("../../seat-pg/migrations/001.sql"),
        include_str!("../../seat-pg/migrations/002.sql"),
        include_str!("../../seat-pg/migrations/003.sql"),
        include_str!("../../seat-pg/migrations/004.sql"),
        "INSERT INTO psyche_seat.seats(name,last_fall) VALUES ('first',2), ('second',0);
         INSERT INTO psyche_seat.records
           SELECT seat, n, CASE WHEN n=4 THEN 'other' ELSE 'writer' END,
                  ARRAY['shop', CASE WHEN n=3 THEN 'bob' ELSE 'alice' END, 'agent'],
                  'step', 'note', 1, 'private body', '{}', '{}'
           FROM generate_series(1,2) seat, generate_series(1,5) n;
         INSERT INTO psyche_seat.sources
           SELECT seat, 'record:' || seq, 1, NULL FROM psyche_seat.records;
         INSERT INTO psyche_seat.sources VALUES
           (1,'input',1,NULL),(2,'elsewhere',1,NULL),(1,'gone',1,1);
         INSERT INTO psyche_seat.edges VALUES
           (1,'input',1), (1,'record:1',2), (2,'elsewhere',1),
           (1,'input',3), (1,'record:3',2), (1,'input',4), (1,'record:4',2),
           (1,'input',5), (1,'record:5',2), (1,'gone',2);
         UPDATE psyche_seat.sources SET fallen=2 WHERE seat=1 AND id='record:5';"
    ))
    .await
    .unwrap();
    let scope = Scope {
        seat: 1,
        engine: "writer",
        owner: ["shop", "alice", "agent"],
    };
    let expected = vec![
        Link {
            parent: "input".into(),
            child: "record:1".into(),
        },
        Link {
            parent: "record:1".into(),
            child: "record:2".into(),
        },
    ];
    let http = http_client::builder().no_proxy().build().unwrap();
    let offline = Neo4j::new(
        http.clone(),
        "http://127.0.0.1:0/db/neo4j/query/v2".parse().unwrap(),
    );
    let answer = offline.read(&db, scope).await.unwrap();
    assert_eq!(answer.source, Source::Postgres);
    assert_eq!(answer.links, expected);
    assert!(offline.rebuild(&mut db, scope).await.is_err());

    let live = Neo4j::new(
        http,
        env::var("PSYCHE_TEST_NEO4J_QUERY_URL")
            .unwrap()
            .parse()
            .unwrap(),
    );
    let bob = Scope {
        owner: ["shop", "bob", "agent"],
        ..scope
    };
    live.rebuild(&mut db, bob).await.unwrap();
    live.rebuild(&mut db, scope).await.unwrap();
    let answer = live.read(&db, scope).await.unwrap();
    assert_eq!(answer.source, Source::Neo4j);
    assert_eq!(answer.links, expected);

    // Seat writes normally deduplicate each pair. Force two copies of
    // a new edge to make the staged graph differ by exactly one row.
    db.batch_execute("INSERT INTO psyche_seat.edges VALUES (1,'input',2),(1,'input',2)")
        .await
        .unwrap();
    assert!(matches!(
        live.rebuild(&mut db, scope).await,
        Err(RebuildError::Mismatch)
    ));
    db.batch_execute("DELETE FROM psyche_seat.edges WHERE seat=1 AND parent='input' AND child=2")
        .await
        .unwrap();
    let preserved = live.read(&db, scope).await.unwrap();
    assert_eq!(preserved.source, Source::Neo4j);
    assert_eq!(preserved.links, expected);

    db.execute(
        include_str!("../../seat-pg/src/withdraw.sql"),
        &[&1_i64, &"record:1"],
    )
    .await
    .unwrap();
    let stale = live.read(&db, scope).await.unwrap();
    assert_eq!(stale.source, Source::Postgres);
    assert!(stale.links.is_empty());
    live.rebuild(&mut db, scope).await.unwrap();
    let fresh = live.read(&db, scope).await.unwrap();
    assert_eq!(fresh.source, Source::Neo4j);
    assert!(fresh.links.is_empty());
    let other = live.read(&db, bob).await.unwrap();
    assert_eq!(other.source, Source::Neo4j);
    assert_eq!(
        other.links,
        [Link {
            parent: "input".into(),
            child: "record:3".into()
        }]
    );
}
