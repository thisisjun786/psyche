// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use common::{client, config, name};
use psyche_outlets::commit::*;
use psyche_seat_pg::PostgresSeat;
use psyche_types::{At, Json, Owner, SourceRef};

const ENGINE: &str = "inputs";

async fn fresh() -> PostgresSeat {
    client().await;
    let seat = PostgresSeat::open(config(), &name(ENGINE)).await.unwrap();
    seat.start(ENGINE).await.unwrap();
    seat
}

fn step(key: &str) -> Step {
    Step {
        engine: ENGINE.into(),
        owner: Owner::new("pg", "reader", "agent").unwrap(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn note(parent: &SourceRef) -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(1),
        body: Json("{}".into()),
        made_from: vec![parent.clone()],
    }
}

async fn acquire(seat: &PostgresSeat, work: &Step, now: u64) -> Claim {
    match seat.claim(work.clone(), At(now), 10, 3).await.unwrap() {
        Claimed::Yours(claim) => claim,
        other => panic!("expected fresh claim, got {other:?}"),
    }
}

// Repeated text can compress below the B-tree index tuple limit.
fn long_prefix() -> String {
    let mut seed = 137_u64;
    (0..16_384)
        .map(|_| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            char::from(b'!' + (seed >> 56) as u8 % 94)
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn long_keys_and_sources_differ_only_at_the_last_byte() {
    let seat = fresh().await;
    let prefix = long_prefix();
    let [mut a, mut b] = ['a', 'b'].map(|suffix| step(&format!("{prefix}{suffix}")));
    let [left, right] = ['x', 'y'].map(|suffix| source(&format!("{prefix}{suffix}")));
    seat.register_source(&left).await.unwrap();
    a.basis.push(left.clone());
    b.basis.push(right.clone());

    let first = acquire(&seat, &a, 1).await;
    let other = acquire(&seat, &b, 1).await;
    seat.release(first).await.unwrap();
    let expired = acquire(&seat, &a, 2).await;
    assert_eq!(
        seat.claim(b.clone(), At(2), 10, 3).await.unwrap(),
        Claimed::Held(At(11))
    );
    assert_eq!(
        seat.commit(other, vec![note(&right)]).await.unwrap(),
        Committed::Written(vec![1])
    );
    let winner = acquire(&seat, &a, 13).await;
    assert!(winner.fence() > expired.fence());
    assert_eq!(
        seat.commit(expired, vec![]).await.unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    let replay = Claim::issue(a.clone(), winner.generation(), winner.fence());
    assert_eq!(
        seat.commit(winner, vec![note(&left)]).await.unwrap(),
        Committed::Written(vec![2])
    );
    assert_eq!(
        seat.commit(replay, vec![]).await.unwrap(),
        Committed::Already(vec![2])
    );
    for work in [&a, &b] {
        assert_eq!(
            seat.claim(work.clone(), At(14), 10, 3).await.unwrap(),
            Claimed::Already
        );
    }

    let rows = seat.read(ENGINE, &a.owner, 0, 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].key, b.key);
    assert_eq!(rows[0].proposal, note(&right));
    assert_eq!(rows[1].key, a.key);
    assert_eq!(rows[1].proposal, note(&left));
    seat.withdraw(&left.id).await.unwrap();
    assert_eq!(
        seat.fallen_since(0, 10).await.unwrap(),
        [(1, left), (2, source("record:2"))]
    );
    assert_eq!(seat.read(ENGINE, &a.owner, 0, 10).await.unwrap(), rows[..1]);
    assert_eq!(
        seat.done(ENGINE, &a.owner, 0, 10).await.unwrap(),
        [(1, b.key), (2, a.key)]
    );
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn nul_in_key_or_basis_refuses_the_claim() {
    let seat = fresh().await;
    let mut bad_basis = step("work");
    bad_basis.basis.push(source("root\0suffix"));
    for invalid in [step("work\0suffix"), bad_basis] {
        assert_eq!(
            seat.claim(invalid, At(1), 10, 3).await.unwrap(),
            Claimed::No(Refusal::Invalid)
        );
    }
    let valid = acquire(&seat, &step("work"), 1).await;
    seat.release(valid).await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn nul_in_a_later_proposal_refuses_the_entire_batch() {
    let seat = fresh().await;
    let parent = source("other");
    let mut kind = note(&parent);
    kind.kind = "note\0suffix".into();
    let mut body = note(&parent);
    body.body = Json("{}\0suffix".into());
    let mut made_from = note(&parent);
    made_from.made_from.push(source("other\0suffix"));

    let work = step("batch");
    for invalid in [kind, body, made_from] {
        let claim = acquire(&seat, &work, 1).await;
        let release = Claim::issue(work.clone(), claim.generation(), claim.fence());
        let mut first = note(&source("root"));
        first.made_from[0].revision = 2;
        assert_eq!(
            seat.commit(claim, vec![first, invalid]).await.unwrap(),
            Committed::Refused(Refusal::Invalid)
        );
        assert!(
            seat.read(ENGINE, &work.owner, 0, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            seat.done(ENGINE, &work.owner, 0, 10)
                .await
                .unwrap()
                .is_empty()
        );
        seat.release(release).await.unwrap();
    }
    // Neither the sequence number nor the parent's revision advanced.
    let claim = acquire(&seat, &work, 1).await;
    assert_eq!(
        seat.commit(claim, vec![note(&source("root"))])
            .await
            .unwrap(),
        Committed::Written(vec![1])
    );
}
