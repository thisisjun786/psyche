// SPDX-License-Identifier: AGPL-3.0-only
//! The shadow index finds what the main index would, has gaps of its own, and
//! loses a withdrawn memory in the same step.
use super::*;
use crate::mind::ports::{
    Edition,
    EmbeddingSpace::{Compatible, RebuildRequired},
};

/// The width that every backend takes.
const WIDTH: usize = 384;

/// Two numbers in the width of the shadow.
fn wide([x, y]: [f32; 2]) -> Vec<f32> {
    let mut vector = vec![0.; WIDTH];
    (vector[0], vector[WIDTH - 1]) = (x, y);
    vector
}

fn items(hits: Vec<crate::mind::ports::Hit>) -> Vec<Item> {
    hits.into_iter().map(|hit| hit.item).collect()
}

pub(super) async fn check(view: &dyn View, owner: &Owner, other: &Owner) {
    for account in [owner, other] {
        view.clear(account).await.unwrap();
    }
    let lines = [
        line(1, 10, "The depot is in Rome."),
        line(2, 30, "The depot moved to Lima."),
        line(3, 40, "The gate is blue."),
    ];
    let main = [[1., 0.], [0.8, 0.6], [0.6, 0.8], [0.96, 0.28], [0.28, 0.96]];
    let mut batch = Batch {
        said: lines.iter().cloned().map(|line| (line, vec![])).collect(),
        claims: vec![
            (1, depot(&lines[0], "Rome", 1), vec![]),
            (2, depot(&lines[1], "Lima", 20), vec![]),
        ],
        verdicts: vec![(3, replacement([1, 2], Why::Changed, (20, 30)))],
        ..Batch::default()
    };
    batch.claims[1].1.revision_state = Some(crate::mind::claim::RevisionState::Approved);
    batch.upto.record = 3;
    let keys: Vec<_> = lines
        .iter()
        .map(|line| Item::Said(line.source.clone()))
        .chain([Item::Claim(1), Item::Claim(2)])
        .collect();
    let narrow: Vec<_> = keys.iter().cloned().zip(main.map(Vec::from)).collect();
    let shadow: Vec<_> = keys.iter().cloned().zip(main.map(wide)).collect();
    for account in [owner, other] {
        let bound = view.bind_embedding(account, "service", 2).await.unwrap();
        assert_eq!(bound, Compatible);
        let bound = view.bind_shadow(account, "local", WIDTH).await.unwrap();
        assert_eq!(bound, Compatible);
        view.apply(account, &batch).await.unwrap();
    }
    for (name, width) in [("another", WIDTH), ("local", 2), ("", WIDTH)] {
        let bound = view.bind_shadow(owner, name, width).await.unwrap();
        assert_eq!(bound, RebuildRequired);
    }
    let gaps = async |account| {
        let mut main = view.missing(account, None, 9).await.unwrap();
        let mut shadow = view.missing_shadow(account, None, 9).await.unwrap();
        main.sort();
        shadow.sort();
        (main, shadow)
    };
    let mut all = keys.clone();
    all.sort();
    assert_eq!(gaps(owner).await, (all.clone(), all.clone()));

    // Each index fills alone, and a stale writer changes neither.
    let upto = batch.upto;
    assert!(
        !view
            .fill_shadow(owner, Mark::default(), &shadow)
            .await
            .unwrap()
    );
    assert!(view.fill_shadow(owner, upto, &shadow[..1]).await.unwrap());
    assert!(
        view.supplement(owner, upto, &[], &narrow[1..])
            .await
            .unwrap()
    );
    let (main_gaps, shadow_gaps) = gaps(owner).await;
    assert_eq!(main_gaps, keys[..1]);
    assert_eq!(shadow_gaps.len(), 4);
    let first = view.missing_shadow(owner, None, 1).await.unwrap();
    let rest = view.missing_shadow(owner, first.last(), 9).await.unwrap();
    assert_eq!(first.len() + rest.len(), 4);
    assert!(!rest.contains(&first[0]));
    let now = Scope::default();
    let near = async |account, scope| {
        let question = wide([1., 0.]);
        let hits = view.by_shadow(account, &question, scope, 9).await.unwrap();
        for hit in &hits {
            assert!((-1.0..=1.0).contains(&hit.score), "{hit:?}");
        }
        items(hits)
    };
    assert_eq!(near(owner, now).await, keys[..1]);
    assert!(near(other, now).await.is_empty());

    // With both full, every scope finds the same in either one.
    assert!(view.fill_shadow(owner, upto, &shadow).await.unwrap());
    assert!(view.supplement(owner, upto, &[], &narrow).await.unwrap());
    assert_eq!(gaps(owner).await, (vec![], vec![]));
    let (early, late) = (Some(Moment(20)), Some(Moment(35)));
    let within = Some(Span {
        from: Some(Moment(5)),
        to: late,
    });
    #[rustfmt::skip]
    let scopes = [
        now,
        Scope { known_by: early, ..now },
        Scope { known_by: late, ..now },
        Scope { replaced: true, ..now },
        Scope { stated: true, ..now },
        Scope { within, ..now },
        Scope { within, known_by: early, replaced: true, ..now },
        Scope { edition: Some(Edition::Latest), ..now },
        Scope { edition: Some(Edition::Approved), ..now },
    ];
    for scope in scopes {
        let expected = items(view.by_meaning(owner, &[1., 0.], scope, 9).await.unwrap());
        assert!(!expected.is_empty(), "{scope:?}");
        assert_eq!(near(owner, scope).await, expected, "{scope:?}");
    }
    let one = view
        .by_shadow(owner, &wide([1., 0.]), now, 1)
        .await
        .unwrap();
    assert_eq!(items(one), keys[..1]);
    for empty in [vec![], wide([0., 0.])] {
        assert!(
            view.by_shadow(owner, &empty, now, 9)
                .await
                .unwrap()
                .is_empty()
        );
    }

    // A withdrawal empties both at once, and a late writer brings nothing back.
    let withdrawal = Batch {
        fallen: vec![lines[0].source.clone()],
        upto: Mark {
            record: 3,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    view.apply(owner, &withdrawal).await.unwrap();
    assert!(!view.fill_shadow(owner, upto, &shadow).await.unwrap());
    let upto = withdrawal.upto;
    assert!(view.fill_shadow(owner, upto, &shadow).await.unwrap());
    assert!(
        view.supplement(owner, upto, &lines[..1], &narrow)
            .await
            .unwrap()
    );
    for scope in scopes {
        let found = near(owner, scope).await;
        assert!(!found.contains(&keys[0]) && !found.contains(&Item::Claim(1)));
    }
    // So does an edit that retires one exact revision.
    let retired = [lines[2].source.clone()];
    assert!(view.retire(owner, upto, &retired).await.unwrap());
    assert!(view.fill_shadow(owner, upto, &shadow).await.unwrap());
    assert!(!near(owner, now).await.contains(&keys[2]));
    assert_eq!(gaps(owner).await, (vec![], vec![]));

    // Another owner keeps its own gaps, and a cleared one starts over.
    assert_eq!(gaps(other).await, (all.clone(), all));
    view.clear(owner).await.unwrap();
    assert!(near(owner, now).await.is_empty());
    let bound = view.bind_shadow(owner, "another", WIDTH).await.unwrap();
    assert_eq!(bound, Compatible);
    for account in [owner, other] {
        view.clear(account).await.unwrap();
    }
}
