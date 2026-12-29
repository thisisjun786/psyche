// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::{Confidence, RevisionState, Visibility};
use crate::mind::{
    ports::{Inspection, Walk},
    recall::{Query, recall},
};
use psyche_outlets::outlets::SourceRef;

pub(super) async fn editions(v: &dyn View, o: &Owner) {
    v.clear(o).await.unwrap();
    let mut batch = Batch::default();
    for (id, at, color, state) in [
        (9, 10, "red", RevisionState::Approved),
        (2, 20, "blue", RevisionState::Edited),
        (7, 30, "green", RevisionState::Approved),
    ] {
        let source = line(id, at, &format!("Atlas {color}"));
        let mut c = depot(&source, color, at);
        c.text.clone_from(&source.text);
        c.about = vec!["Atlas".into()];
        // The selected edition also depends on its predecessor. Only its
        // direct quote belongs in the answer, even across multiple bases.
        if id == 2 {
            c.derived_from.push(record(9));
        }
        if id == 7 {
            c.derived_from.push(record(2));
        }
        c.revision_state = Some(state);
        c.confidence = Some(Confidence::High);
        batch.claims.push((id, c, vec![1., 0.]));
        batch.said.push((source, vec![]));
    }
    batch.verdicts = vec![
        (10, replacement([9, 2], Why::Changed, (20, 20))),
        (11, replacement([2, 7], Why::Changed, (30, 30))),
    ];
    batch.upto.record = 11;
    v.apply(o, &batch).await.unwrap();
    for (question, cutoff, selected, color) in [
        ("Atlas 최신 수정본", 19, 9, "red"),
        ("Atlas 최신 수정본", 20, 2, "blue"),
        ("Atlas 납품 승인본", 20, 9, "red"),
        ("Atlas 납품 승인본", 30, 7, "green"),
    ] {
        let mut q = Query::new(o, question, Moment(40));
        q.scope.known_by = Some(Moment(cutoff));
        q.per_path = 1;
        let answer = recall(v, &q).await.unwrap();
        let note = answer.note.unwrap();
        assert!(
            note.text.contains(color),
            "{question} {cutoff}: {}",
            note.text
        );
        for (id, name) in [(2, "blue"), (7, "green"), (9, "red")] {
            assert_eq!(note.text.contains(name), id == selected, "{}", note.text);
            assert_eq!(
                note.from.contains(&SourceRef::from(&record(id))),
                id == selected,
                "{}",
                note.text
            );
            assert_eq!(
                note.from
                    .contains(&SourceRef::from(&line(id, 0, "").source)),
                id == selected,
                "{}",
                note.text
            );
        }
        assert!(note.text.contains("high"));
        assert!(
            note.text
                .contains(if selected == 2 { "edited" } else { "approved" })
        );
    }
    let versions = v.versions(o, 2).await.unwrap();
    assert_eq!(
        versions.iter().map(|k| k.seq).collect::<Vec<_>>(),
        [9, 2, 7]
    );
    assert_eq!(
        versions[0].claim.revision_state,
        Some(RevisionState::Approved)
    );
    let mut q = Query::new(o, "Atlas", Moment(40));
    q.scope.edition = Some(crate::mind::ports::Edition::Approved);
    v.apply(
        o,
        &Batch {
            fallen: vec![record(7)],
            upto: Mark {
                record: 11,
                withdrawal: 1,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    let previous = recall(v, &q).await.unwrap().note.unwrap();
    assert!(previous.text.contains("red") && !previous.text.contains("blue"));
    assert_eq!(
        v.versions(o, 2)
            .await
            .unwrap()
            .iter()
            .map(|k| k.seq)
            .collect::<Vec<_>>(),
        [9, 2]
    );
    // Hiding a citation in one answer must not remove the stored dependency.
    assert_eq!(
        v.claims(o, &[2]).await.unwrap()[0].claim.derived_from,
        [record(9)]
    );
    v.apply(
        o,
        &Batch {
            fallen: vec![record(9)],
            upto: Mark {
                record: 11,
                withdrawal: 2,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    q.scope.edition = Some(crate::mind::ports::Edition::Latest);
    assert!(recall(v, &q).await.unwrap().note.is_none());
    v.clear(o).await.unwrap();
}

pub(super) async fn aliases(v: &dyn View, o: &Owner) {
    v.clear(o).await.unwrap();
    let mut batch = Batch::default();
    for (id, a, p, b) in [
        (1, "Atlas", "same_as", "Orion"),
        (2, "Orion", "same_as", "Lyra"),
        (3, "Lyra", "document_link", "docs/Launch.md"),
        (4, "Lyra", "status", "Ready"),
        (5, "Secret", "same_as", "Lyra"),
        (6, "Foreign", "same_as", "Lyra"),
        (7, "Mine", "same_as", "Lyra"),
        (8, "Derived", "same_as", "Lyra"),
    ] {
        let source = line(id, 1, &format!("{a} {p} {b}"));
        let mut c = depot(&source, b, 0);
        c.text.clone_from(&source.text);
        c.relation = Some(Relation {
            subject: a.into(),
            predicate: p.into(),
            object: b.into(),
        });
        c.about.clear();
        if id == 5 {
            c.visibility = Visibility::Private;
        }
        if id == 8 {
            c.derived_from.push(record(5));
        }
        if id >= 5 {
            batch.said.push((source, vec![1., 0.]));
        }
        if id == 6 || id == 7 {
            c.kind = Kind::Reading;
            c.holder = if id == 7 { o.agent() } else { "another" }.into();
        }
        batch.claims.push((id, c, vec![1., 0.]));
    }
    // A verdict can draw an otherwise hidden peer into evidence expansion.
    batch.verdicts.push((
        9,
        Verdict {
            earlier: record(4),
            later: record(8),
            standing: Standing::Undecided,
            boundary: None,
            learned_at: Moment(2),
        },
    ));
    batch.upto.record = 9;
    v.apply(o, &batch).await.unwrap();
    let read = Inspection {
        minimum: batch.upto,
        known_by: None,
        limit: 20,
        fiction: false,
    };
    assert!(v.shared(o, &[5, 6, 7, 8], read).await.unwrap().is_empty());
    assert_eq!(
        v.shared(o, &[4], read).await.unwrap(),
        [(2, 1), (3, 1), (4, 1)]
    );
    assert!(
        v.walk(o, Walk::Near("Secret"), Moment(5), 2, read)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        v.walk(o, Walk::Inside("Lyra", "same_as"), Moment(5), 2, read)
            .await
            .unwrap(),
        [("Atlas".into(), 2), ("Orion".into(), 1)]
    );
    let note = recall(v, &Query::new(o, "Lyra", Moment(5)))
        .await
        .unwrap()
        .note
        .unwrap();
    assert!(
        !note.from.contains(&SourceRef::from(&record(8))),
        "{}",
        note.text
    );
    for name in ["Secret", "Derived", "Foreign"] {
        assert!(!note.text.contains(name), "{}", note.text);
    }
    for scope in [
        Scope::default(),
        Scope {
            replaced: true,
            known_by: Some(Moment(5)),
            ..Scope::default()
        },
    ] {
        for (id, alias) in [(5, "Secret"), (6, "Foreign"), (8, "Derived")] {
            assert!(
                v.by_links(o, &[Item::Claim(id)], &[], scope, 20)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                v.by_links(o, &[], &[alias.into()], scope, 20)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(v.by_words(o, alias, scope, 20).await.unwrap().is_empty());
        }
        for hits in [
            v.by_meaning(o, &[1., 0.], scope, 20).await.unwrap(),
            v.by_time(o, Span::default(), scope, 20).await.unwrap(),
        ] {
            assert!(hits.iter().all(|h| match &h.item {
                Item::Claim(id) => !matches!(id, 5 | 6 | 8),
                Item::Said(source) => source.id == "line-7",
            }));
        }
        for name in ["Atlas", "Mine", "Launch.md", "docs/Launch.md"] {
            let hits = v.by_links(o, &[], &[name.into()], scope, 20).await.unwrap();
            assert!(
                hits.iter().any(|h| h.item == Item::Claim(4)),
                "{name} {hits:?}"
            );
            assert!(
                !hits
                    .iter()
                    .any(|h| matches!(h.item, Item::Claim(5 | 6 | 8)))
            );
        }
    }
    let mut other = depot(&line(10, 2, "other"), "archive/Launch.md", 0);
    other.relation = Some(Relation {
        subject: "Other".into(),
        predicate: "document_link".into(),
        object: "archive/Launch.md".into(),
    });
    v.apply(
        o,
        &Batch {
            claims: vec![(10, other, vec![])],
            upto: Mark {
                record: 10,
                withdrawal: 0,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    assert!(
        v.by_links(o, &[], &["Launch.md".into()], Scope::default(), 20)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        v.by_links(o, &[], &["docs/Launch.md".into()], Scope::default(), 20)
            .await
            .unwrap()
            .iter()
            .any(|h| h.item == Item::Claim(4))
    );
    v.clear(o).await.unwrap();
}

pub(super) async fn replay(v: &dyn View, o: &Owner) {
    for dated in [false, true] {
        v.clear(o).await.unwrap();
        let mut batch = Batch::default();
        for (id, date, city) in [(1, 6, "Kyoto"), (2, 1, "Oslo")] {
            let mut c = depot(&line(id, 9 + date, city), city, date);
            c.learned_at = Moment(20 + id as i64);
            if !dated {
                c.held = Span::default();
            }
            batch.claims.push((id, c, vec![]));
        }
        let mut change = replacement([1, 2], Why::Changed, (1, 30));
        if !dated {
            change.boundary = None;
        }
        batch.verdicts.push((3, change));
        batch.upto.record = 3;
        v.apply(o, &batch).await.unwrap();
        // These are untagged facts, not an explicit document revision chain.
        let scope = Scope::default();
        let before = Scope {
            known_by: Some(Moment(29)),
            ..scope
        };
        assert_eq!(v.by_words(o, "depot", before, 10).await.unwrap().len(), 2);
        let hits = v.by_words(o, "depot", scope, 10).await.unwrap();
        let rows = v.claims(o, &[1, 2]).await.unwrap();
        let verdict = &v.verdicts(o, &[1]).await.unwrap()[0].1;
        if dated {
            assert_eq!(
                hits.iter().map(|h| &h.item).collect::<Vec<_>>(),
                [&Item::Claim(1)]
            );
            assert_eq!(rows[1].replaced_by, Some(1));
            assert_eq!(verdict, &replacement([2, 1], Why::Changed, (6, 30)));
        } else {
            assert_eq!(hits.len(), 2, "both unresolved accounts remain available");
            assert!(rows.iter().all(|r| r.replaced_by.is_none()));
            assert_eq!(rows[0].undecided, [2]);
            assert_eq!(verdict.standing, Standing::Undecided);
        }
    }
    v.clear(o).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::recall::{MemoryView, tests::run};
    #[test]
    fn latest_and_delivery_have_separate_sources() {
        run(editions(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
    #[test]
    fn replay_uses_valid_time_not_old_verdict_direction() {
        run(replay(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
    #[test]
    fn hidden_aliases_cannot_seed_or_bridge_search() {
        run(aliases(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
}
