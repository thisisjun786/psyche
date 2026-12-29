// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_cognition::mind::recall::{Query, recall};

const DAY: i64 = 86_400_000;
const YESTERDAY: i64 = 99 * DAY;

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_crowded_period_keeps_its_relevant_entry_in_any_storage_order() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let told = |text: String, at: i64| {
        let mut told = fact("orchid", "source");
        (told.text, told.held) = (text, Span::default());
        (told.said_at, told.learned_at) = (Some(Moment(at)), Moment(at));
        told
    };
    // Older entries fill the searches by words and by meaning.
    let mut others: Vec<_> = (0..300)
        .map(|n| match n % 2 {
            0 => (told(format!("planted orchid {n}"), n * 1_000), vec![]),
            _ => (told(format!("other flower {n}"), n * 1_000), vec![1., 0.]),
        })
        .collect();
    others.extend((0..157).map(|n| (told(format!("chore {n}"), YESTERDAY + n), vec![0., 1.])));
    // One is found by its words and the other by its meaning.
    for (name, text, vector) in [
        ("words", "planted orchid by the gate", vec![]),
        ("meaning", "put a flower in the ground", vec![1., 0.2]),
    ] {
        for at in [0, 300, 436, 457] {
            let owner = &Owner::new("p", &format!("period-{name}-{at}"), "a").unwrap();
            view.clear(owner).await.unwrap();
            let mut stored = others.clone();
            stored.insert(at, (told(text.into(), YESTERDAY + 500), vector.clone()));
            let batch = Batch {
                claims: (1..).zip(stored).map(|(n, (c, v))| (n, c, v)).collect(),
                upto: Mark {
                    record: 1_000,
                    withdrawal: 0,
                },
                ..Batch::default()
            };
            view.apply(owner, &batch).await.unwrap();
            let now = Moment(100 * DAY + DAY / 2);
            let mut q = Query::new(owner, "What planted orchid yesterday?", now);
            q.vector = &[1., 0.];
            q.timeout = std::time::Duration::from_secs(20);
            let hits = recall(&view, &q).await.unwrap().ranking.hits;
            let target = Item::Claim(at as u64 + 1);
            let place = hits.iter().position(|hit| hit.item == target);
            assert!(
                place.is_some_and(|p| p < 12),
                "{name} stored at {at}: {place:?}"
            );
            view.clear(owner).await.unwrap();
        }
    }
}
