// SPDX-License-Identifier: AGPL-3.0-only
//! What a restore does in a build without messengers.
#![cfg(not(feature = "channel"))]
use psys_backend::{
    Restored,
    clock::{Clock, Misfire, Plan, When},
    store::FileStore,
};
use psys_outlets::rows::{Change, RowError, RowStore, Settle};
use psys_types::At;

#[tokio::test]
async fn a_restore_settles_the_clock_and_never_passes_over_an_open_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let plan = Plan::new(When::Once { at_ms: 50_000 }, Misfire::CoalesceOne);
    Clock::new(&store).put("tide", plan, At(1)).await.unwrap();
    Restored.settle(&store, At(2)).await.unwrap();

    let open = Change::put("delivery/open/report".into(), 0, &()).unwrap();
    store.commit(vec![open]).await.unwrap();
    let refused = Restored.settle(&store, At(3)).await;
    assert!(matches!(refused, Err(RowError::Invalid(_))), "{refused:?}");
}
