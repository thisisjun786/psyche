// SPDX-License-Identifier: AGPL-3.0-only
use deadpool_postgres::{Manager, Pool};
use psys_cognition::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Relation, Span, Standing, Verdict, Why},
    ports::{Batch, EmbeddingSpace, Item, Mark, STALE_MARK, Said, Scope, View},
};
use psys_outlets::Owner;
use psys_recall_pg::PgView;
use tokio_postgres::NoTls;

#[path = "view/erasure.rs"]
mod erasure;
#[path = "view/extremes.rs"]
mod extremes;
#[path = "view/historical.rs"]
mod historical;
#[path = "view/peer_replay.rs"]
mod peer_replay;
#[path = "view/peers.rs"]
mod peers;
#[path = "view/period.rs"]
mod period;
#[path = "view/recovery.rs"]
pub mod recovery;
#[path = "view/shadow.rs"]
mod shadow;
#[path = "view/widths.rs"]
mod widths;

fn pool() -> Pool {
    let cfg = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    Pool::builder(Manager::new(cfg, NoTls))
        .max_size(4)
        .build()
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn shared_view_contract() {
    let view = PgView::new(pool(), 2).await.unwrap();
    psys_cognition::mind::recall::assert_view(
        &view,
        &Owner::new("p", "contract", "a").unwrap(),
        &Owner::new("p", "contract", "b").unwrap(),
    )
    .await;
}

/// The database keeps what its own copy of the rules gave, so it has to agree
/// with the one that the index in memory uses.
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn particles_are_cut_the_same_way_here_and_in_memory() {
    let pool = pool();
    PgView::new(pool.clone(), 2).await.unwrap();
    let stems = [
        "프시케",
        "psyche",
        "서울",
        "부산",
        "민준이",
        "고양이",
        "휴가",
        "주간회의",
        "집",
        "나",
        "가",
        "100",
        "gpt-5",
        "C++",
        "행복🍀",
        "이사",
        "인천",
        "구조",
        "3천",
        "이천",
        "총 수십",
        "이십삼",
        "우리 프로젝트",
        "강원도",
        "고속도로",
        "자전거도로",
        "해상도",
        "여의도",
        "제주도",
        "전문가",
        "활주로",
        "에서",
        "",
        " ",
        "!",
    ];
    let particles = [
        "",
        "은",
        "는",
        "이",
        "가",
        "을",
        "를",
        "와",
        "과",
        "랑",
        "이랑",
        "에",
        "엔",
        "에서",
        "에서는",
        "한테",
        "한테서",
        "께",
        "께서",
        "에게",
        "에게서",
        "의",
        "로",
        "으로",
        "으로는",
        "까지",
        "까지도",
        "부터",
        "처럼",
        "도",
        "만",
        "만은",
        "하고",
        "입니다",
    ];
    let words: Vec<_> = stems
        .iter()
        .flat_map(|stem| particles.iter().map(move |end| format!("{stem}{end}")))
        .collect();
    let db = pool.get().await.unwrap();
    let sql = "SELECT array_agg(psyche_atropos.stem(word) ORDER BY n)
        FROM unnest($1::text[]) WITH ORDINALITY AS t(word,n)";
    let cut: Vec<String> = db.query_one(sql, &[&words]).await.unwrap().get(0);
    for (word, cut) in words.iter().zip(cut) {
        assert_eq!(cut, psys_cognition::mind::korean::stem(word), "{word:?}");
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn only_lines_and_claim_kinds_can_enter_search() {
    let pool = pool();
    let view = PgView::new(pool.clone(), 2).await.unwrap();
    let owner = &Owner::new("p", "authority", "a").unwrap();
    view.clear(owner).await.unwrap();
    let kinds = [
        Kind::Fact,
        Kind::Event,
        Kind::Hearsay,
        Kind::Opinion,
        Kind::Reading,
        Kind::Page,
    ];
    let mut batch = Batch::default();
    batch.said.push((line("source", 1), vec![]));
    for kind in kinds {
        let mut claim = fact("Rome", "source");
        claim.kind = kind;
        batch.upto.record += 1;
        batch.claims.push((batch.upto.record, claim, vec![]));
    }
    view.apply(owner, &batch).await.unwrap();
    let stored = view.claims(owner, &[1, 2, 3, 4, 5, 6]).await.unwrap();
    assert!(stored.iter().map(|row| row.claim.kind).eq(kinds));
    let db = pool.get().await.unwrap();
    // A journal marker records a revision without retaining retired words.
    let invalid = db.execute(
        r#"INSERT INTO psyche_atropos.docs(owner,ref,body,known,names,evidence,parents,words,fallen)
           VALUES ('["p","authority","a"]','{"journal":"old"}',
                   '{"revision":2,"kind":"method","text":"private"}',0,'{}','{}','{}','',true)"#,
        &[],
    ).await.expect_err("journal marker with retained content");
    assert_eq!(
        invalid.as_db_error().unwrap().constraint(),
        Some("searchable_document_kind")
    );
    // Bypass the Rust types. A missing sequence must not disguise a proposal as a line.
    for seq in [Some(7_i64), None] {
        for kind in ["hypothesis", "method", "unknown"] {
            let error = db.execute(
                r#"INSERT INTO psyche_atropos.docs(owner,ref,seq,body,known,names,evidence,parents,words)
                   VALUES ('["p","authority","a"]','{"id":"extra","revision":1}',$1,
                           jsonb_build_object('kind',$2::text,'text','extra',
                                              'source','{"id":"extra","revision":1}'::jsonb),
                           1,'{}','{}','{}','extra')"#,
                &[&seq, &kind],
            ).await.expect_err("non-claim document");
            assert_eq!(
                error.as_db_error().unwrap().constraint(),
                Some("searchable_document_kind")
            );
        }
    }
    for body in [serde_json::json!({}), serde_json::json!({"kind":null})] {
        let error = db.execute(
            r#"UPDATE psyche_atropos.docs SET body=$1 WHERE owner='["p","authority","a"]' AND seq=1"#,
            &[&body],
        ).await.expect_err("claim without a kind");
        assert_eq!(
            error.as_db_error().unwrap().constraint(),
            Some("searchable_document_kind")
        );
    }
    view.clear(owner).await.unwrap();
}

fn reference(id: &str) -> Ref {
    Ref {
        id: id.into(),
        revision: 1,
    }
}

fn line(id: &str, place: u64) -> Said {
    Said {
        of: None,
        utc_offset_min: None,
        source: reference(id),
        session: "session".into(),
        place,
        speaker: "A".into(),
        person: false,
        other: false,
        at: Moment(-2),
        text: format!("dispatch {id}"),
    }
}

fn fact(name: &str, source: &str) -> Claim {
    Claim {
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind: Kind::Fact,
        holder: "A".into(),
        origin: None,
        text: format!("common {name}"),
        relation: Some(Relation {
            subject: "Ada".into(),
            predicate: "city".into(),
            object: name.into(),
        }),
        about: vec![],
        held: Span {
            from: Some(Moment(1)),
            to: None,
        },
        said_at: None,
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at: Moment(1),
        fiction: false,
        evidence: vec![Quote {
            line: reference(source),
            start: 0,
            end: 1,
        }],
        derived_from: vec![],
        replaces: None,
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn replay_restores_history_and_withdrawals_without_crossing_owners() {
    let pool = pool();
    let view = PgView::new(pool.clone(), 2).await.unwrap();
    let a = &Owner::new("a/b", "c", "agent").unwrap();
    let other = &Owner::new("a", "b/c", "agent").unwrap();
    let mut end = fact("ended", "x");
    let verdict = |later: &str, standing| Verdict {
        earlier: reference("record:2"),
        later: reference(later),
        standing,
        boundary: Some(Moment(10)),
        learned_at: Moment(40),
    };
    end.relation = None;
    end.held.from = Some(Moment(15));
    end.learned_at = Moment(30);
    let mut both = fact("Paris", "x");
    both.evidence.extend(fact("Paris", "y").evidence);
    let mut derived = fact("reading", "y");
    derived.relation = None;
    derived.derived_from.push(reference("record:6"));
    let mut page = derived.clone();
    page.derived_from = vec![reference("record:7")];
    let batch = Batch {
        said: vec![(line("x", 1), vec![0., 1.]), (line("y", 9), vec![0., 1.])],
        claims: vec![
            (2, fact("Rome", "y"), vec![1., 0.]),
            (5, both, vec![1., 1.]),
            (6, end, vec![]),
            (7, derived, vec![]),
            (8, page, vec![]),
        ],
        verdicts: vec![
            (9, verdict("record:6", Standing::Replaces(Why::Ended))),
            (10, verdict("record:5", Standing::Undecided)),
            (11, verdict("record:7", Standing::Repeats)),
        ],
        upto: Mark {
            record: 11,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.clear(other).await.unwrap();
    view.apply(other, &batch).await.unwrap();
    // A stored vector settles the width of its owner.
    let wide = PgView::new(pool.clone(), 3).await.unwrap();
    assert_eq!(
        wide.bind_embedding(other, "wide", 3).await.unwrap(),
        EmbeddingSpace::RebuildRequired
    );
    let mut previous = None;
    for _ in 0..2 {
        view.clear(a).await.unwrap();
        assert_eq!(view.mark(a).await.unwrap(), Mark::default());
        let (one, two) = tokio::join!(view.apply(a, &batch), view.apply(a, &batch));
        one.unwrap();
        two.unwrap();
        let history = view.versions(a, 6).await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].repeats, [7]);
        assert_eq!(view.verdicts(a, &[2, 6, 7]).await.unwrap(), batch.verdicts);
        assert_eq!(history[0].claim.held.to, None);
        let gap = Scope {
            within: Some(Span {
                from: Some(Moment(10)),
                to: Some(Moment(15)),
            }),
            replaced: true,
            ..Scope::default()
        };
        assert!(view.by_words(a, "Rome", gap, 1).await.unwrap().is_empty());
        let past = Scope {
            known_by: Some(Moment(39)),
            ..Scope::default()
        };
        assert_eq!(
            view.by_words(a, "rome", past, 1).await.unwrap()[0].item,
            Item::Claim(2)
        );
        let now = Scope::default();
        assert!(view.by_words(a, "rome", now, 1).await.unwrap().is_empty());
        let withdrawal = Batch {
            fallen: vec![reference("x")],
            upto: Mark {
                record: 11,
                withdrawal: 1,
            },
            ..Batch::default()
        };
        view.apply(a, &withdrawal).await.unwrap();
        assert_eq!(view.apply(a, &batch).await.unwrap_err().0, STALE_MARK);
        let kept = view.claims(a, &[2, 5, 6, 7, 8]).await.unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].undecided, [5]);
        assert!(kept[0].repeats.is_empty());
        assert_eq!(view.verdicts(a, &[2]).await.unwrap(), batch.verdicts[1..2]);
        assert_eq!(kept[1].undecided, [2]);
        assert_eq!(kept[0].claim.held.to, None);
        assert_eq!(kept[1].claim.evidence, fact("Paris", "y").evidence);
        let hits = view.by_meaning(a, &[1., 0.], now, 10).await.unwrap();
        assert_eq!(
            hits.iter().map(|h| h.item.clone()).collect::<Vec<_>>(),
            [Item::Claim(2), Item::Claim(5), Item::Said(reference("y"))]
        );
        let words = view.by_words(a, "rome common", now, 10).await.unwrap();
        assert!(words[0].score > words[1].score);
        let links = view
            .by_links(a, &[Item::Claim(2)], &[], now, 10)
            .await
            .unwrap();
        assert_eq!(links[0].item, Item::Claim(5));
        let time = view
            .by_time(
                a,
                Span {
                    from: None,
                    to: Some(Moment(0)),
                },
                now,
                10,
            )
            .await
            .unwrap();
        assert_eq!(time[0].item, Item::Said(reference("y")));
        let all_known = Scope {
            known_by: Some(Moment(100)),
            ..Scope::default()
        };
        assert_eq!(
            hits,
            view.by_meaning(a, &[1., 0.], all_known, 10).await.unwrap()
        );
        assert_eq!(
            links,
            view.by_links(a, &[Item::Claim(2)], &[], all_known, 10)
                .await
                .unwrap()
        );
        for probe in [now, all_known] {
            let nearest = view
                .by_time(
                    a,
                    Span {
                        from: None,
                        to: Some(Moment(0)),
                    },
                    probe,
                    10,
                )
                .await
                .unwrap();
            assert_eq!(time, nearest);
        }
        let snapshot = (
            kept,
            hits,
            words,
            links,
            time,
            view.lines(a, &[reference("y")], 1).await.unwrap(),
        );
        if let Some(first) = previous {
            assert_eq!(first, snapshot);
        }
        previous = Some(snapshot);
    }
    assert_eq!(view.claims(other, &[6, 7, 8]).await.unwrap().len(), 3);
    view.clear(a).await.unwrap();
    view.clear(other).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn separate_deltas_restore_predecessors_and_respect_old_falls() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let a = &Owner::new("p", "deltas", "a").unwrap();
    view.clear(a).await.unwrap();
    let mut batch = Batch {
        claims: vec![
            (1, fact("Rome", "x"), vec![1., 0.]),
            (2, fact("Paris", "y"), vec![0., 1.]),
        ],
        upto: Mark {
            record: 2,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(a, &batch).await.unwrap();
    batch.claims.clear();
    batch.verdicts.push((
        3,
        Verdict {
            earlier: reference("record:1"),
            later: reference("record:2"),
            standing: Standing::Replaces(Why::Changed),
            boundary: Some(Moment(5)),
            learned_at: Moment(10),
        },
    ));
    batch.upto.record = 3;
    view.apply(a, &batch).await.unwrap();
    let now = Scope::default();
    let visible = view.by_meaning(a, &[1., 0.], now, 10).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].item, Item::Claim(2));
    batch.verdicts.clear();
    batch.fallen = vec![reference("record:3"), reference("gone")];
    batch.upto.withdrawal = 2;
    view.apply(a, &batch).await.unwrap();
    let mut child = fact("late", "x");
    child.derived_from.push(reference("record:4"));
    batch.fallen.clear();
    batch.claims = vec![
        (4, fact("late", "gone"), vec![1., 0.]),
        (5, child, vec![1., 0.]),
    ];
    batch.upto.record = 5;
    view.apply(a, &batch).await.unwrap();
    let visible = view.by_meaning(a, &[1., 0.], now, 10).await.unwrap();
    assert_eq!(
        visible.into_iter().map(|h| h.item).collect::<Vec<_>>(),
        [Item::Claim(1), Item::Claim(2)]
    );
    assert_eq!(
        view.by_time(a, Span::default(), now, 10)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        view.by_links(a, &[], &["Rome".into()], now, 1)
            .await
            .unwrap()[0]
            .item,
        Item::Claim(1)
    );
    view.clear(a).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn late_parent_carries_fiction_and_invalid_batch_rolls_back() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let a = &Owner::new("p", "fiction", "a").unwrap();
    view.clear(a).await.unwrap();
    let mut parent = fact("Venice", "a");
    parent.fiction = true;
    let mut child = fact("Berlin", "b");
    child.derived_from.push(reference("record:2"));
    let mut batch = Batch {
        claims: vec![
            (3, child, vec![]),
            (2, parent, vec![1.]),
            (1, fact("London", "c"), vec![]),
        ],
        upto: Mark {
            record: 3,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    assert_ne!(view.apply(a, &batch).await.unwrap_err().0, STALE_MARK);
    assert_eq!(view.mark(a).await.unwrap(), Mark::default());
    batch.claims[1].2.push(0.);
    view.apply(a, &batch).await.unwrap();
    let result = view.claims(a, &[3, 1]).await.unwrap();
    assert!(result[0].claim.fiction);
    assert!(result[0].undecided.is_empty());
    assert!(result[1].undecided.is_empty());
    view.clear(a).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn clustered_cosine_matches_independent_angular_neighbors() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let owner = &Owner::new("p", "clusters", "a").unwrap();
    let other = &Owner::new("p", "clusters", "b").unwrap();
    let mut batch = Batch::default();
    let mut angles = Vec::new();
    let vector = |angle: f32| vec![angle.cos(), angle.sin()];
    for group in 0..4_u16 {
        for i in 0..32_u16 {
            let angle = f32::from(group) + 0.008 * f32::from(i);
            let seq = u64::from(group * 32 + i) + 1;
            batch.claims.push((seq, fact("city", "a"), vector(angle)));
            batch.upto.record = seq;
            angles.push((angle, Item::Claim(seq)));
        }
    }
    for a in [owner, other] {
        view.clear(a).await.unwrap();
        view.apply(a, &batch).await.unwrap();
    }
    let mut total = 0;
    for q in 0..64_u16 {
        let angle = f32::from(q / 16) + 0.016 * f32::from(q % 16) + 0.002;
        angles.sort_by(|a, b| (a.0 - angle).abs().total_cmp(&(b.0 - angle).abs()));
        let hits = view
            .by_meaning(owner, &vector(angle), Scope::default(), 10)
            .await
            .unwrap();
        let common = angles[..10]
            .iter()
            .filter(|(_, id)| hits.iter().any(|h| &h.item == id))
            .count();
        assert!(common >= 8, "query {q}, {common} true neighbors");
        total += common;
    }
    assert!(total * 100 >= 98 * 640, "{total} of 640 neighbors");
    assert_eq!(total, 640);
    for a in [owner, other] {
        view.clear(a).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn rare_terms_and_single_hop_outrank_common_names() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let a = &Owner::new("p", "links", "a").unwrap();
    view.clear(a).await.unwrap();
    let mut b = Batch::default();
    for (id, left, right, text) in [
        (1, "Ada", "Hub", "review running"),
        (2, "Hub", "Rome", "review"),
        (3, "Rome", "South", "review"),
        (4, "Ada", "Rare", "72891"),
        (5, "Hub", "West", "review"),
        (6, "Hub", "East", "review"),
    ] {
        let mut c = fact(right, &id.to_string());
        c.relation.as_mut().unwrap().subject = left.into();
        c.text = text.into();
        b.claims.push((id, c, vec![]));
        b.upto.record = id;
    }
    view.apply(a, &b).await.unwrap();
    let s = Scope::default();
    let words = view.by_words(a, "review 72891", s, 6).await.unwrap();
    assert_eq!(words[0].item, Item::Claim(4));
    assert!(view.by_words(a, "run", s, 6).await.unwrap().is_empty());
    let links = view.by_links(a, &[], &["ada".into()], s, 6).await.unwrap();
    assert!(links.iter().any(|h| h.item == Item::Claim(2)));
    assert!(!links.iter().any(|h| h.item == Item::Claim(3)));
    let weighted = view
        .by_links(a, &[], &["Hub".into(), "Rare".into()], s, 6)
        .await
        .unwrap();
    assert_eq!(weighted[0].item, Item::Claim(4));
    view.clear(a).await.unwrap();
}

#[path = "view/hygiene.rs"]
mod hygiene;
