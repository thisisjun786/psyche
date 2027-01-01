// SPDX-License-Identifier: AGPL-3.0-only
//! Rows that came back from a backup do nothing for a second time.
use psys_backend::{
    Error, Restored,
    channel::{Outbound, Place},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Sent, State},
    store::{Change, FileStore, Store},
};
use psys_outlets::rows::{RowError, Settle};
use psys_types::At;

const BACKUP: At = At(1_000);
const RESTORE: At = At(10_500);

#[tokio::test]
async fn a_restored_store_sends_wakes_and_permits_nothing_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let ledger = Deliveries::new(&store);
    let place = Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    };
    for id in ["busy", "flying", "waiting"] {
        let message = Outbound::text(place.clone(), id);
        ledger.enqueue(id, &message, BACKUP).await.unwrap();
    }
    ledger.claim("flying", BACKUP).await.unwrap();
    let attempt = ledger.claim("busy", BACKUP).await.unwrap();
    let later = Sent::Refused {
        reason: "busy".into(),
        retry_after_ms: Some(1 << 50),
    };
    ledger
        .settle("busy", attempt.number, later, BACKUP)
        .await
        .unwrap();
    let clock = Clock::new(&store);
    let every = When::Every {
        every_ms: 1_000,
        from_ms: 0,
    };
    let plan = Plan::new(every, Misfire::CatchUp { most: 9 });
    clock.put("tide", plan.clone(), BACKUP).await.unwrap();
    clock.put("paused", plan, BACKUP).await.unwrap();
    clock.pause("paused").await.unwrap();

    Restored.settle(&store, RESTORE).await.unwrap();

    let open = ledger.open().await.unwrap();
    assert_eq!(open.len(), 3);
    for delivery in open {
        assert!(
            matches!(delivery.state, State::Unknown { .. }),
            "{delivery:?}"
        );
        let again = ledger.claim(&delivery.id, At(u64::MAX)).await;
        assert_eq!(again, Err(Error::CheckFirst));
    }
    assert!(clock.poll(RESTORE).await.unwrap().fires.is_empty());
    assert_eq!(clock.next_wake().await.unwrap(), Some(At(11_000)));
}

#[tokio::test]
async fn a_damaged_row_stops_the_settling_under_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let key = "clock/schedule/tide".to_owned();
    let damaged = Change {
        key: key.clone(),
        expect: 0,
        body: Some("{".into()),
    };
    store.commit(vec![damaged]).await.unwrap();
    let settled = Restored.settle(&store, RESTORE).await;
    assert_eq!(settled, Err(RowError::Damaged(key)));
}
