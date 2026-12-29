// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use common::{client, config, name};
use psyche_outlets::commit::{Claimed, Commit, Step, StepKey, Unsure};
use psyche_seat_pg::PostgresSeat;
use psyche_types::{At, Owner};
use tokio::sync::Mutex;
use tokio::time::{Duration, timeout};
use tokio_postgres::Client;

// Dropping a trigger needs an exclusive table lock, even on unrelated rows.
static SERIAL: Mutex<()> = Mutex::const_new(());
const ENGINE: &str = "settings";

fn step() -> Step {
    Step {
        engine: ENGINE.into(),
        owner: Owner::new("pg", "reader", "agent").unwrap(),
        key: StepKey("work".into()),
        basis: vec![],
        seen: None,
    }
}

async fn pid(db: &Client, app: &str, previous: Option<i32>) -> i32 {
    db.query_one(
        "SELECT pid FROM pg_stat_activity WHERE application_name=$1
         AND datname=current_database() AND usename=current_user
         AND pid IS DISTINCT FROM $2",
        &[&app, &previous],
    )
    .await
    .unwrap()
    .get(0)
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn blocked_claim_is_unsure_and_next_claim_reconnects() {
    let _guard = SERIAL.lock().await;
    let mut db = client().await;
    let fixture = name("blocked");
    let mut cfg = config();
    cfg.application_name(&fixture);
    let seat = PostgresSeat::open(cfg, &fixture).await.unwrap();
    seat.start(ENGINE).await.unwrap();
    let before = pid(&db, &fixture, None).await;

    let lock = db.transaction().await.unwrap();
    lock.query_one(
        "SELECT id FROM psyche_seat.seats WHERE name=$1 FOR UPDATE",
        &[&fixture],
    )
    .await
    .unwrap();
    let result = timeout(Duration::from_secs(12), seat.claim(step(), At(1), 10, 3))
        .await
        .expect("claim did not time out while the seat row was locked");
    assert!(matches!(result, Err(Unsure(_))));
    lock.rollback().await.unwrap();

    let retry = seat.claim(step(), At(1), 10, 3).await.unwrap();
    assert!(matches!(retry, Claimed::Yours(_)));
    // The old backend may still be exiting when the retry finishes.
    assert_ne!(pid(&db, &fixture, Some(before)).await, before);
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn bootstrap_and_claim_override_asynchronous_commit() {
    let _guard = SERIAL.lock().await;
    let db = client().await;
    // Ensure the table exists before installing the check for a fresh seat.
    PostgresSeat::open(config(), &name("schema")).await.unwrap();
    let fixture = name("sync");
    db.batch_execute(&format!(
        "CREATE FUNCTION psyche_seat.{fixture}() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF current_setting('synchronous_commit') <> 'on' THEN
                 RAISE EXCEPTION 'asynchronous seat %', TG_OP;
             END IF;
             RETURN NULL;
         END; $$;
         CREATE CONSTRAINT TRIGGER {fixture} AFTER INSERT OR UPDATE ON psyche_seat.seats
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.name='{fixture}')
         EXECUTE FUNCTION psyche_seat.{fixture}()"
    ))
    .await
    .unwrap();

    let mut cfg = config();
    cfg.options("-c synchronous_commit=off");
    let result = async {
        let seat = PostgresSeat::open(cfg, &fixture).await?;
        seat.start(ENGINE).await?;
        seat.claim(step(), At(1), 10, 3).await
    }
    .await;

    db.batch_execute(&format!(
        "DROP TRIGGER {fixture} ON psyche_seat.seats;
         DROP FUNCTION psyche_seat.{fixture}()"
    ))
    .await
    .unwrap();
    assert!(matches!(result.unwrap(), Claimed::Yours(_)));
}
