// SPDX-License-Identifier: MIT
use super::support::*;
use psyche_outlets::At;
use std::sync::Arc;

#[tokio::test]
async fn four_villagers_live_three_days_without_a_contradiction() {
    let home = tempfile::tempdir().unwrap();
    let village = Village::open(home.path(), plan(3), Arc::new(Storyteller)).await;
    let end = At(START + 3 * DAY);
    // A day has four journals of three steps and two meetings of four.
    assert_eq!(village.live(end).await, 3 * (4 * 3 + 2 * 4));
    let records = village.records().await;
    assert_eq!(contradictions(&records), Vec::<String>::new());
    assert!(
        records
            .iter()
            .all(|r| r.proposal.kind != "world_gap" && r.proposal.kind != "world_absent"),
        "a lived day has no gap and no missed meeting"
    );
    assert_eq!(village.settle(end).await, 0);
}
