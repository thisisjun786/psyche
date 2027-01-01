// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_cognition::mind::{engine::peer::PeerEntry, ports::JournalDelta};
use serde_json::json;

fn entry(observer: &str, target: &str, n: u64) -> PeerEntry {
    serde_json::from_value(json!({
        "observer":observer, "target":target, "kind":"taste", "topic":"tea",
        "text":format!("oolong {observer} {n}"), "confidence":"medium", "learned_at":20,
        "evidence":[{"claim":n-2,"deduction":n-1,"line":reference(&format!("line-{n}")),
                     "session":"s","reason":"asked twice","experience":1},
                    {"claim":n-4,"deduction":n-3,"line":reference(&format!("other-{n}")),
                     "session":"s","reason":"liked the scent","experience":2}]
    }))
    .unwrap()
}

fn key(owner: &Owner) -> String {
    json!([owner.product(), owner.person(), owner.agent()]).to_string()
}

async fn entries(view: &PgView, owner: &Owner, target: &str) -> Vec<(u64, PeerEntry)> {
    view.peer_entries(owner, target).await.unwrap().unwrap()
}

async fn project(
    view: &PgView,
    owner: &Owner,
    expected: Mark,
    batch: &Batch,
    peers: Vec<(u64, PeerEntry)>,
) -> bool {
    view.apply_journal(
        owner,
        batch,
        &JournalDelta {
            expected,
            peers,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector and role creation"]
async fn peers_are_private_ordered_and_outside_search() {
    // Reuse the same connection to catch settings leaking between transactions.
    let cfg = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let pool = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(1)
        .build()
        .unwrap();
    let v = PgView::new(pool.clone(), 2).await.unwrap();
    let a = &Owner::new("p", "peers", "a").unwrap();
    let b = &Owner::new("p", "peers", "b").unwrap();
    let other = &Owner::new("p", "elsewhere", "a").unwrap();
    let mut batch = Batch::default();
    batch.upto.record = 15;
    for o in [a, b, other] {
        v.clear(o).await.unwrap();
        let agent = o.agent();
        let first = (5, entry(agent, o.person(), 5));
        let last = (15, entry(agent, o.person(), 15));
        let rows = vec![last.clone(), first.clone()];
        assert!(project(&v, o, Mark::default(), &batch, rows.clone()).await);
        assert!(!project(&v, o, Mark::default(), &batch, rows).await);
        assert_eq!(entries(&v, o, o.person()).await, [first, last]);
        // Rows that an earlier version projected stay in the table unread.
        let mut db = pool.get().await.unwrap();
        let tx = db.transaction().await.unwrap();
        tx.query_one(
            "SELECT set_config('psyche_atropos.owner',$1,true),
                    set_config('psyche_atropos.observer',$2,true)",
            &[&key(o), &agent],
        )
        .await
        .unwrap();
        for (seq, target, kind) in [
            (11_i64, o.person(), "feeling"),
            (12, o.person(), "relationship"),
            (13, agent, "taste"),
        ] {
            let copied = tx
                .execute(
                    "INSERT INTO psyche_atropos.peer_entries
                         (owner,seq,observer,target,kind,topic,text,confidence,learned_at,evidence,sources)
                     SELECT owner,$1,observer,$2,$3,topic,text,confidence,learned_at,evidence,sources
                     FROM psyche_atropos.peer_entries WHERE owner=$4 AND seq=5",
                    &[&seq, &target, &kind, &key(o)],
                )
                .await
                .unwrap();
            assert_eq!(copied, 1);
        }
        tx.commit().await.unwrap();
        drop(db);
        assert_eq!(entries(&v, o, o.person()).await.len(), 2);
        assert!(entries(&v, o, agent).await.is_empty());
        assert!(entries(&v, o, "unknown").await.is_empty());
        assert!(
            v.by_words(o, "oolong", Scope::default(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(v.missing(o, None, 10).await.unwrap().is_empty());
    }
    let mut db = pool.get().await.unwrap();
    let tx = db.transaction().await.unwrap();
    let role = format!("peer_reader_{}", std::process::id());
    tx.batch_execute(&format!(
        "CREATE ROLE {role} NOSUPERUSER NOBYPASSRLS;
        GRANT {role} TO CURRENT_USER WITH SET TRUE;
        GRANT USAGE ON SCHEMA psyche_atropos TO {role};
        GRANT SELECT, UPDATE ON psyche_atropos.peer_entries TO {role};
        SET LOCAL ROLE {role}"
    ))
    .await
    .unwrap();
    let forced: bool = tx
        .query_one(
            "SELECT relrowsecurity AND relforcerowsecurity
             FROM pg_class WHERE oid='psyche_atropos.peer_entries'::regclass",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(forced);
    for (settings, count) in [
        ("", 0),
        (r#"SET LOCAL psyche_atropos.owner='["p","peers","a"]'"#, 0),
        ("SET LOCAL psyche_atropos.observer='b'", 0),
        ("SET LOCAL psyche_atropos.observer='a'", 5),
        ("SET LOCAL psyche_atropos.owner=''", 0),
    ] {
        if !settings.is_empty() {
            tx.batch_execute(settings).await.unwrap();
        }
        assert_eq!(
            tx.query("SELECT seq FROM psyche_atropos.peer_entries", &[])
                .await
                .unwrap()
                .len(),
            count
        );
    }
    tx.batch_execute(r#"SET LOCAL psyche_atropos.owner='["p","peers","a"]'"#)
        .await
        .unwrap();
    let denied = tx
        .execute(
            r#"UPDATE psyche_atropos.peer_entries
               SET owner='["p","elsewhere","a"]',seq=20 WHERE seq=5"#,
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(
        denied.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
    tx.rollback().await.unwrap();
    drop(db);

    batch.upto.record = 20;
    let bad = JournalDelta {
        expected: v.mark(a).await.unwrap(),
        peers: vec![(20, entry("b", a.person(), 20))],
        ..Default::default()
    };
    assert!(v.apply_journal(a, &batch, &bad).await.is_err());
    assert_eq!(v.mark(a).await.unwrap().record, 15);
    v.clear(a).await.unwrap();
    assert!(entries(&v, a, a.person()).await.is_empty());
    assert_eq!(entries(&v, b, b.person()).await.len(), 2);
    assert_eq!(entries(&v, other, other.person()).await.len(), 2);
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn peer_losses_survive_late_arrival_and_restore_replay() {
    let v = PgView::new(pool(), 2).await.unwrap();
    let o = &Owner::new("p", "peer-loss", "a").unwrap();
    let mut old = Batch::default();
    old.upto.record = 30;
    let mut peers: Vec<_> = (5..=30)
        .step_by(5)
        .map(|n| (n, entry("a", o.person(), n)))
        .collect();
    peers[4].1.evidence[0].line = Ref {
        id: "line-20".into(),
        revision: 2,
    };
    let keep = peers[4].clone();
    let loss = Batch {
        fallen: vec![
            reference("record:5"),
            reference("record:6"),
            reference("record:14"),
            Ref {
                id: "line-30".into(),
                revision: 2,
            },
        ],
        upto: Mark {
            record: 30,
            withdrawal: 1,
        },
        ..Default::default()
    };
    // Restore a stale projection, then replay withdrawals. Repeat in reverse
    // order to cover losses that precede the first appearance of a peer.
    for late in [false, true] {
        v.clear(o).await.unwrap();
        if !late {
            assert!(project(&v, o, Mark::default(), &old, peers.clone()).await);
            assert_eq!(entries(&v, o, o.person()).await, peers);
        }
        v.apply(o, &loss).await.unwrap();
        assert!(
            v.retire(o, loss.upto, &[reference("line-20")])
                .await
                .unwrap()
        );
        if !late {
            assert_eq!(
                entries(&v, o, o.person()).await,
                std::slice::from_ref(&keep)
            );
        }
        assert!(!project(&v, o, Mark::default(), &old, peers.clone()).await);
        for record in [31, 32] {
            let batch = Batch {
                upto: Mark {
                    record,
                    withdrawal: 1,
                },
                ..Default::default()
            };
            assert!(project(&v, o, v.mark(o).await.unwrap(), &batch, peers.clone()).await);
            assert_eq!(
                entries(&v, o, o.person()).await,
                std::slice::from_ref(&keep)
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn supplemental_line_revisions_remove_peers_under_the_same_mark() {
    let v = PgView::new(pool(), 2).await.unwrap();
    let o = &Owner::new("p", "peer-versions", "a").unwrap();
    v.clear(o).await.unwrap();
    let mut batch = Batch::default();
    batch.upto.record = 5;
    let mut original = line("line-5", 1);
    let mut delta = JournalDelta::default();
    delta.include(reference("stretch"), std::slice::from_ref(&original.source));
    delta.peers.push((5, entry("a", o.person(), 5)));
    batch.said.push((original.clone(), vec![]));
    assert!(v.apply_journal(o, &batch, &delta).await.unwrap());
    assert_eq!(entries(&v, o, o.person()).await, delta.peers);
    original.source.revision += 1;
    assert!(v.supplement(o, batch.upto, &[original], &[]).await.unwrap());
    assert!(entries(&v, o, o.person()).await.is_empty());
    assert_eq!(v.mark(o).await.unwrap(), batch.upto);
}
