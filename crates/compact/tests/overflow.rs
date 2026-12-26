//! A realistic window: 200,000 tokens, a fixed front of 8,000, a summary of 2,000.
use psyche_compact::{Budget, Error, Group, Protect, Summary, Trigger, plan_groups, retained};
const WINDOW: u64 = 200_000;
const FRONT: u64 = 8_000;
fn g(id: u64, tokens: u64) -> Group<u64> {
    Group {
        id,
        tokens,
        protect: None,
    }
}

/// The goal lives only in the first handoff. Then one batch of parallel reads jumps over the window.
#[test]
fn an_overflow_keeps_what_the_earlier_summary_said() {
    let mut journal: Vec<_> = (1..=20).map(|id| g(id, 9_500)).collect();
    let first = plan_groups(
        &journal,
        Budget::new(WINDOW),
        Trigger::Automatic { used: 198_000 },
    )
    .unwrap()
    .unwrap();
    let (cut, anchors, summary) = first
        .finish(Some(
            "GOAL: move invoice VIOLET-59. NEVER mail the client. Decision: retain the receipt."
                .into(),
        ))
        .unwrap();
    assert!(summary.contains("VIOLET-59"));
    journal.push(g(21, 90_000));
    journal.push(g(22, 95_000));
    let visible: Vec<_> = retained(&journal, &cut, &anchors)
        .unwrap()
        .into_iter()
        .cloned()
        .collect();
    let used = FRONT + 2_000 + visible.iter().map(|g| g.tokens).sum::<u64>();
    assert!(
        used > WINDOW,
        "the summary request itself holds {used} and is rejected as well"
    );
    let recovery = plan_groups(
        &visible,
        Budget::new(WINDOW),
        Trigger::TooLong {
            already_reduced: false,
            previous: &summary,
        },
    )
    .unwrap()
    .unwrap();
    println!("{:?}", recovery.summary);
    assert!(matches!(recovery.summary, Summary::Local(_)));
    let (_, _, text) = recovery.finish(None).unwrap();
    assert!(
        text.contains("VIOLET-59"),
        "the model now reads only: {text}"
    );
    assert!(text.starts_with(&summary));
}

/// Every shortening rewrites the whole front. It must buy room for many turns.
#[test]
fn an_automatic_cut_buys_room_for_more_than_one_turn() {
    for held in [0u64, 60_000, 120_000, 150_000, 170_000, 180_000] {
        let mut journal = vec![
            g(1, 4_000),
            Group {
                id: 2,
                tokens: held,
                protect: Some(Protect::Pending(vec!["c".into()])),
            },
        ];
        let (mut from, mut anchors, mut cuts, mut refused) = (1u64, vec![], 0, 0);
        let mut limits = std::collections::BTreeMap::new();
        for id in 3..=62 {
            journal.push(g(id, 3_000));
            let visible: Vec<_> = retained(&journal, &from, &anchors)
                .unwrap()
                .into_iter()
                .cloned()
                .collect();
            let used = FRONT
                + if cuts > 0 { 2_000 } else { 0 }
                + visible
                    .iter()
                    .map(|g| g.tokens.min(*limits.get(&g.id).unwrap_or(&u64::MAX)))
                    .sum::<u64>();
            match plan_groups(&visible, Budget::new(WINDOW), Trigger::Automatic { used }) {
                Ok(None) => {}
                Ok(Some(p)) => {
                    cuts += 1;
                    limits.extend(p.short_views.iter().copied());
                    let (f, a, _) = p.finish(Some("s".into())).unwrap();
                    from = f;
                    anchors = a;
                }
                Err(Error::NoProgress) => refused += 1,
                Err(e) => panic!("{e:?}"),
            }
        }
        println!("held open {held}: {cuts} cuts and {refused} NoProgress in 60 turns");
        assert!(cuts <= 6, "held open {held}: {cuts} cuts in 60 turns");
    }
}
