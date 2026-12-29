// SPDX-License-Identifier: AGPL-3.0-only
mod common;
mod transactions {
    pub mod gate;
}

use common::{client, config, name};
use psyche_outlets::commit::*;
use psyche_seat_pg::PostgresSeat;
use psyche_types::{At, Json, Owner, SourceRef};
use transactions::gate::Gate;

const ENGINE: &str = "transactions";

fn step(key: &str) -> Step {
    Step {
        engine: ENGINE.into(),
        owner: Owner::new("pg", "reader", "agent").unwrap(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    }
}

async fn claim(seat: &PostgresSeat, key: &str, now: u64) -> Claim {
    let Claimed::Yours(claim) = seat.claim(step(key), At(now), 10, 3).await.unwrap() else {
        panic!("expected a fresh claim for {key}")
    };
    claim
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn proposal(parents: &[&str]) -> Proposal {
    Proposal {
        kind: "test".into(),
        at: At(1),
        body: Json("{}".into()),
        made_from: parents.iter().map(|id| source(id)).collect(),
    }
}

// Only the second proposal's second parent can invalidate this batch.
fn batch() -> Vec<Proposal> {
    vec![proposal(&["other"]), proposal(&["other", "root"])]
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn shared_descendants_fall_once_in_record_order() {
    let seat = PostgresSeat::open(config(), &name("diamond"))
        .await
        .unwrap();
    seat.start(ENGINE).await.unwrap();
    for (key, parents) in [
        ("first", vec!["root"]),
        ("second", vec!["root"]),
        ("shared", vec!["record:1", "record:2"]),
        ("leaf", vec!["record:3", "other"]),
    ] {
        let claim = claim(&seat, key, 1).await;
        assert!(matches!(
            seat.commit(claim, vec![proposal(&parents)]).await.unwrap(),
            Committed::Written(_)
        ));
    }
    seat.withdraw("root").await.unwrap();
    seat.withdraw("root").await.unwrap();
    seat.withdraw("other").await.unwrap();
    assert_eq!(
        seat.fallen_since(0, 10).await.unwrap(),
        [
            (1, source("root")),
            (2, source("record:1")),
            (3, source("record:2")),
            (4, source("record:3")),
            (5, source("record:4")),
            (6, source("other")),
        ]
    );
    assert!(records(&seat, 0).await.is_empty());
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn lost_commit_connection_is_unsure_until_the_next_claim() {
    let gate = Gate::new().await;
    let [a, _, reader] = &gate.seats;
    let pending = claim(a, "cut", 1).await;
    let fence = pending.fence();
    let result = gate.interrupt(a.commit(pending, batch())).await;
    assert!(matches!(result, Err(Unsure(_))));

    // Termination in the deferred trigger aborts the transaction. Once the
    // lease expires the same handle must reconnect and grant a new fence.
    let retry = claim(a, "cut", 12).await;
    assert!(retry.fence() > fence);
    assert!(records(reader, 0).await.is_empty());
    assert_eq!(
        a.commit(retry, batch()).await.unwrap(),
        Committed::Written(vec![1, 2])
    );
    assert_eq!(
        reader.claim(step("cut"), At(23), 10, 3).await.unwrap(),
        Claimed::Already
    );
    assert_eq!(
        records(reader, 0).await,
        [(1, step("cut").key), (2, step("cut").key)]
    );
    gate.remove().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn withdrawal_first_refuses_the_whole_batch() {
    let gate = Gate::new().await;
    let [a, b, reader] = &gate.seats;
    a.register_source(&source("root")).await.unwrap();
    let pending = claim(b, "batch", 1).await;
    let (withdrawn, committed, _) = gate
        .race(
            a.withdraw("root"),
            b.commit(pending, batch()),
            async { assert!(reader.fallen_since(0, 10).await.unwrap().is_empty()) },
            None::<std::future::Ready<()>>,
        )
        .await;
    withdrawn.unwrap();
    assert_eq!(committed.unwrap(), Committed::Refused(Refusal::Withdrawn));
    assert!(records(reader, 0).await.is_empty());
    assert!(
        reader
            .done(ENGINE, &step("batch").owner, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        reader.fallen_since(0, 10).await.unwrap(),
        [(1, source("root"))]
    );
    gate.remove().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn commit_first_withdraws_only_the_dependent_record() {
    let gate = Gate::new().await;
    let [a, b, reader] = &gate.seats;
    a.register_source(&source("root")).await.unwrap();
    let pending = claim(a, "batch", 1).await;
    let work = step("batch");
    let (committed, withdrawn, _) = gate
        .race(
            a.commit(pending, batch()),
            b.withdraw("root"),
            async { assert!(records(reader, 0).await.is_empty()) },
            Some(async {
                let rows = reader.read(ENGINE, &work.owner, 0, 10).await.unwrap();
                let actual: Vec<_> = rows.into_iter().map(|r| r.proposal).collect();
                assert_eq!(actual, batch());
                assert!(reader.fallen_since(0, 10).await.unwrap().is_empty());
            }),
        )
        .await;
    assert_eq!(committed.unwrap(), Committed::Written(vec![1, 2]));
    withdrawn.unwrap();
    assert_eq!(records(reader, 0).await, [(1, work.key.clone())]);
    assert_eq!(
        reader.done(ENGINE, &work.owner, 0, 10).await.unwrap(),
        [(2, work.key)]
    );
    assert_eq!(
        reader.fallen_since(0, 10).await.unwrap(),
        [(1, source("root")), (2, source("record:2"))]
    );
    gate.remove().await;
}

async fn records(reader: &PostgresSeat, after: u64) -> Vec<(u64, StepKey)> {
    reader
        .read(ENGINE, &step("").owner, after, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.seq, r.key))
        .collect()
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn readers_cannot_advance_past_an_uncommitted_writer() {
    let gate = Gate::new().await;
    let [a, b, reader] = &gate.seats;
    let first = claim(a, "a", 1).await;
    let second = claim(b, "b", 1).await;
    let (left, right, cursor) = gate
        .race(
            a.commit(first, vec![proposal(&["x"]), proposal(&["x"])]),
            b.commit(second, vec![proposal(&["y"])]),
            async { assert!(records(reader, 0).await.is_empty()) },
            Some(async {
                let page = records(reader, 0).await;
                assert_eq!(page, [(1, step("a").key), (2, step("a").key)]);
                page.last().unwrap().0
            }),
        )
        .await;
    assert_eq!(left.unwrap(), Committed::Written(vec![1, 2]));
    assert_eq!(right.unwrap(), Committed::Written(vec![3]));
    assert_eq!(records(reader, cursor.unwrap()).await, [(3, step("b").key)]);

    let (left, right, cursor) = gate
        .race(
            a.withdraw("x"),
            b.withdraw("y"),
            async { assert!(reader.fallen_since(0, 10).await.unwrap().is_empty()) },
            Some(async {
                let page = reader.fallen_since(0, 10).await.unwrap();
                assert_eq!(
                    page,
                    [
                        (1, source("x")),
                        (2, source("record:1")),
                        (3, source("record:2"))
                    ]
                );
                page.last().unwrap().0
            }),
        )
        .await;
    left.unwrap();
    right.unwrap();
    assert_eq!(
        reader.fallen_since(cursor.unwrap(), 10).await.unwrap(),
        [(4, source("y")), (5, source("record:3"))]
    );
    assert!(records(reader, 0).await.is_empty());
    gate.remove().await;
}
