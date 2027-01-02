// SPDX-License-Identifier: AGPL-3.0-only
//! Needs `PSYCHE_RECOVERY_TEST_URL` like the other tests:
//! `cargo test --release -p psys-session-journal-pg --test reading -- --ignored --nocapture`
#![cfg(unix)]
#[path = "../../record/tests/support/reading.rs"]
mod reading;
#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "../../record/tests/support/store.rs"]
mod store;
use psys_session_journal_pg::PgJournals;
use tokio_postgres::{Config, NoTls};

#[tokio::test]
#[ignore = "a measurement, run it alone in a release build"]
async fn one_conversation_beside_many_rows() {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable PostgreSQL 18");
    let mut config: Config = url.parse().unwrap();
    let (admin, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let name = format!("reading_{}", uuid::Uuid::new_v4().simple());
    let sql = format!("CREATE DATABASE {name}");
    admin.batch_execute(&sql).await.unwrap();
    config.dbname(&name);
    let folder = tempfile::tempdir().unwrap();
    let open = || PgJournals::open(config.clone(), "one", folder.path(), None).unwrap();
    // A change here always raises the edition, so no row has to grow old.
    reading::measure(
        "PostgreSQL",
        &open().sessions(),
        || (),
        || open().sessions(),
    )
    .await;
    let sql = format!("DROP DATABASE {name} WITH (FORCE)");
    admin.batch_execute(&sql).await.unwrap();
}
