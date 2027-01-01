// SPDX-License-Identifier: AGPL-3.0-only
//! Databases that last for one test, in the PostgreSQL 18 that
//! `PSYCHE_RECOVERY_TEST_URL` names.
use tokio_postgres::Client;

pub async fn connect(url: &str) -> Client {
    let (config, _) = psys_ledger_pg::local_config(url).unwrap();
    let (db, driver) = config.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(driver);
    db
}

/// A fresh database for the test, which goes even if the test fails.
pub async fn database<F: Future<Output = ()> + Send + 'static>(
    name: &str,
    test: impl FnOnce(String) -> F,
) {
    let base = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable local PostgreSQL 18");
    let admin = connect(&base).await;
    let name = format!("corpus_{name}_{}", std::process::id());
    let make = format!("CREATE DATABASE {name}");
    admin.batch_execute(&make).await.unwrap();
    let url = match base.contains("://") {
        true => format!("{base}?dbname={name}"),
        false => format!("{base} dbname={name}"),
    };
    let (config, _) = psys_ledger_pg::local_config(&url).unwrap();
    psys_ledger_pg::PostgresSeat::prepare(config).await.unwrap();
    let result = tokio::spawn(test(url)).await;
    let drop = format!("DROP DATABASE {name} WITH (FORCE)");
    admin.batch_execute(&drop).await.unwrap();
    result.unwrap();
}

pub async fn number(db: &Client, sql: &str) -> i64 {
    db.query_one(sql, &[]).await.unwrap().get(0)
}
