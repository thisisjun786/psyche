// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_permission::Allowed;

fn token(gate: &Gate, kind: Kind) -> Allowed {
    let call = Call {
        act: Act {
            id: 0,
            rev: 0,
            kind,
        },
        tool: "sample".into(),
        args: "{}".into(),
    };
    let Decision::Allowed(allowed) = gate.decide(&key(), RunId(1), call, None) else {
        panic!("expected permission")
    };
    allowed
}

async fn damaged_start(tag: &str, edit: impl FnOnce(&mut Vec<u8>)) -> Fixture {
    let p = Fixture::new(tag);
    let gate = Gate::new(Box::new(Yes));
    p.write(&["before"]).await;
    let mut s = p.session(&gate).await.unwrap();
    s.begin(vec![token(&gate, Kind::Outward)]).await.unwrap();
    drop(s);
    let mut bytes = fs::read(&p.0).unwrap();
    edit(&mut bytes);
    fs::write(&p.0, bytes).unwrap();
    p
}

fn flip(bytes: &mut [u8]) {
    let at = bytes.len() - 100;
    bytes[at] ^= 1;
}

#[tokio::test]
async fn a_damaged_last_start_blocks_outward_work_until_settled() {
    let p = damaged_start("start", |b| flip(b)).await;
    let gate = Gate::new(Box::new(Yes));
    let mut s = p.session(&gate).await.unwrap();
    assert!(s.torn());
    assert!(s.begin(vec![token(&gate, Kind::Outward)]).await.is_err());
    assert_eq!(s.read().len(), 1);
    s.begin(vec![token(&gate, Kind::Read)]).await.unwrap();
}

#[tokio::test]
async fn a_doubtful_tail_stays_doubtful_across_opens() {
    let p = damaged_start("persistent", |b| flip(b)).await;
    assert_eq!(p.open().await, Ok((1, true)));
    let gate = Gate::new(Box::new(Yes));
    for _ in 0..3 {
        let mut s = p.session(&gate).await.unwrap();
        assert!(!s.torn());
        assert!(s.begin(vec![token(&gate, Kind::Outward)]).await.is_err());
    }
    let mut s = p.session(&gate).await.unwrap();
    s.settle_doubtful_tail(vec![]).await.unwrap();
    drop(s);
    let mut s = p.session(&gate).await.unwrap();
    assert_eq!(s.doubtful_tail(), None);
    s.begin(vec![token(&gate, Kind::Outward)]).await.unwrap();
    drop(s);
    let mut bytes = fs::read(&p.0).unwrap();
    flip(&mut bytes);
    fs::write(&p.0, bytes).unwrap();
    assert_eq!(p.session(&gate).await.unwrap().doubtful_tail(), Some(1));
}

#[tokio::test]
async fn a_damaged_final_newline_is_doubtful() {
    for change in [false, true] {
        let p = damaged_start("newline", |b| {
            b.pop();
            if change {
                b.push(b'!');
            }
        })
        .await;
        let gate = Gate::new(Box::new(Yes));
        let mut s = p.session(&gate).await.unwrap();
        assert!(s.begin(vec![token(&gate, Kind::Outward)]).await.is_err());
    }
}

#[tokio::test]
async fn a_short_tail_without_a_newline_is_not_doubtful() {
    let p = damaged_start("partial", |b| b.truncate(b.len() - 12)).await;
    let gate = Gate::new(Box::new(Yes));
    let mut s = p.session(&gate).await.unwrap();
    assert!(s.torn());
    s.begin(vec![token(&gate, Kind::Outward)]).await.unwrap();
}
