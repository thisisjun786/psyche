// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{RevisionState, Visibility},
    ports::{Edition, Inspection},
};

pub(super) async fn compare(v: &dyn View, o: &Owner) {
    v.clear(o).await.unwrap();
    let mut batch = Batch::default();
    for (id, name) in [(1, "A"), (2, "B"), (3, "C"), (4, "parent"), (5, "private")] {
        let mut c = depot(&line(id, 1, name), name, 1);
        if id <= 3 {
            c.kind = Kind::Reading;
            c.holder = name.into();
        }
        if id == 3 || id == 4 {
            c.derived_from = vec![record(id + 1)];
        }
        if id == 5 {
            c.holder = o.agent().into();
            c.visibility = Visibility::Private;
        }
        batch.claims.push((id, c, vec![]));
    }
    batch.upto.record = 5;
    v.apply(o, &batch).await.unwrap();
    let read = Inspection {
        minimum: batch.upto,
        known_by: None,
        limit: 10,
        fiction: false,
    };
    assert_eq!(
        v.differences(o, "depot", read).await.unwrap(),
        [("A".into(), "B".into(), "location".into())]
    );
    v.clear(o).await.unwrap();
}

pub(super) async fn citations(v: &dyn View, o: &Owner) {
    for text in ["발사", "발사 Secret"] {
        v.clear(o).await.unwrap();
        let source = line(1, 1, text);
        let mut public = depot(&source, "Launch", 1);
        public.text = text.split_whitespace().next().unwrap().into();
        public.evidence[0].end = "발사".len() as u32;
        let mut private = depot(&source, "Secret", 1);
        private.visibility = Visibility::Private;
        private.holder = "someone else".into();
        let batch = Batch {
            said: vec![(source.clone(), vec![])],
            claims: vec![
                (1, public, vec![]),
                (2, private, vec![]),
                (3, depot(&source, "Launch", 1), vec![]),
            ],
            upto: Mark {
                record: 3,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        v.apply(o, &batch).await.unwrap();
        for around in [0, 1] {
            let lines = v
                .lines(o, std::slice::from_ref(&source.source), around)
                .await
                .unwrap();
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].text.trim(), "발사");
            assert_eq!(lines[0].text.len(), text.len());
        }
        assert!(
            v.by_words(o, "Secret", Scope::default(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        v.apply(
            o,
            &Batch {
                fallen: vec![record(1)],
                upto: Mark {
                    record: 3,
                    withdrawal: 1,
                },
                ..Batch::default()
            },
        )
        .await
        .unwrap();
        assert!(v.lines(o, &[source.source], 0).await.unwrap().is_empty());
    }
    v.clear(o).await.unwrap();
}

pub(super) async fn revisions(v: &dyn View, o: &Owner) {
    for (dated, hidden) in [(false, false), (true, false), (true, true)] {
        v.clear(o).await.unwrap();
        let mut batch = Batch::default();
        for (id, date) in [(1, 6), (2, 4), (3, 1)] {
            let mut c = depot(&line(id, id as i64, "revision"), "Rome", date);
            c.revision_state = Some(if id == 2 {
                RevisionState::Edited
            } else {
                RevisionState::Approved
            });
            if !dated {
                c.held = Span::default();
            }
            if id == 2 && hidden {
                c.visibility = Visibility::Private;
                c.holder = "someone else".into();
            }
            batch.claims.push((id, c, vec![]));
        }
        for (id, at) in [(1, 2), (2, 3)] {
            let mut change = replacement([id, id + 1], Why::Changed, (at, at));
            change.boundary = None;
            batch.verdicts.push((id + 3, change));
        }
        batch.upto.record = 5;
        v.apply(o, &batch).await.unwrap();
        for (edition, at, selected) in [
            (Edition::Approved, 2, 1),
            (Edition::Approved, 3, 3),
            (Edition::Latest, 3, 3),
        ] {
            let scope = Scope {
                edition: Some(edition),
                known_by: Some(Moment(at)),
                ..Scope::default()
            };
            let hits = v.by_words(o, "depot", scope, 10).await.unwrap();
            assert_eq!(
                hits.iter().map(|h| &h.item).collect::<Vec<_>>(),
                [&Item::Claim(selected)],
                "{edition:?} dated={dated} hidden={hidden} at={at}"
            );
        }
    }
    v.clear(o).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::recall::{MemoryView, tests::run};
    #[test]
    fn comparisons_cannot_disclose_private_ancestors() {
        run(compare(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
    #[test]
    fn shared_citations_keep_only_public_bytes() {
        run(citations(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
    #[test]
    fn explicit_editions_survive_missing_or_retroactive_dates() {
        run(revisions(
            &MemoryView::default(),
            &Owner::new("p", "reader", "a").unwrap(),
        ));
    }
}
