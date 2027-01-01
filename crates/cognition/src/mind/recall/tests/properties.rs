// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::collections::BTreeSet;

#[test]
fn unknown_origins_keep_distinct_equal_words_and_their_ranks() {
    let mut derived = claim(3, "signal");
    derived.evidence.clear();
    derived.derived_from = vec![record(1), record(2)];
    let view = load(
        vec![line(1, "signal"), line(2, "signal")],
        vec![
            (1, claim(1, "signal")),
            (2, claim(2, "signal")),
            (3, derived),
        ],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "signal", Moment(4));
    q.vector = &[1., 0.];
    let result = run(recall(&view, &q)).unwrap();
    let expected = [
        Item::Claim(1),
        Item::Claim(2),
        Item::Claim(3),
        Item::Said(line(1, "").source),
        Item::Said(line(2, "").source),
    ];
    assert_eq!(result.ranking.hits.len(), expected.len());
    for ((hit, item), rank) in result.ranking.hits.iter().zip(expected).zip(1_u32..) {
        assert_eq!(hit.item, item);
        assert_eq!(hit.ranks[&Path::Meaning], rank);
        assert_eq!(hit.ranks[&Path::Words], rank);
        assert!((hit.score - 2.0 / (60.0 + f64::from(rank))).abs() < 1e-12);
    }
    let evidence = run(Evidence::load(&view, &q, &result.ranking)).unwrap();
    assert_eq!(evidence.roots[&3], [line(1, "").source, line(2, "").source]);
}

#[test]
fn fusion_and_output_stay_within_live_owner_and_unicode_budget() {
    let o = owner("a");
    let other = owner("b");
    // Exhaust every withdrawal subset of four source/claim pairs. Distinct
    // foreign IDs catch index leaks and colliding IDs catch hydration leaks.
    for mask in 0..16_u64 {
        let mut batch = Batch {
            upto: Mark {
                record: 20,
                withdrawal: 1,
            },
            ..Batch::default()
        };
        let mut expected = BTreeSet::new();
        for n in 1..=4 {
            let text = format!("Mira 水🔹 \"\n id{n}.");
            let l = line(n, &text);
            if mask & (1 << (n - 1)) != 0 {
                batch.fallen.extend([l.source.clone(), record(n)]);
            } else {
                expected.extend([Item::Said(l.source.clone()), Item::Claim(n)]);
            }
            batch.said.push((l, vec![1., 0.]));
            batch.claims.push((n, claim(n, &text), vec![1., 0.]));
        }
        let view = MemoryView::default();
        run(view.apply(&o, &batch)).unwrap();
        run(view.apply(
            &other,
            &Batch {
                said: vec![
                    (line(1, "Mira foreign"), vec![1., 0.]),
                    (line(8, "Mira foreign"), vec![1., 0.]),
                ],
                claims: vec![(9, claim(8, "Mira foreign"), vec![1., 0.])],
                upto: batch.upto,
                ..Batch::default()
            },
        ))
        .unwrap();
        let mut q = Query::new(&o, "Mira last week", Moment(0));
        q.vector = &[1., 0.];
        for budget in [0, 17, 169, 220, 411, 900, 16_000, usize::MAX] {
            q.chars = budget;
            let result = run(recall(&view, &q)).unwrap();
            assert_eq!(
                result
                    .ranking
                    .hits
                    .into_iter()
                    .map(|r| r.item)
                    .collect::<BTreeSet<_>>(),
                expected
            );
            if budget >= 900 && !expected.is_empty() {
                assert!(result.note.is_some());
            }
            if let Some(note) = result.note {
                assert!(note.text.chars().count() <= budget);
                assert!(!note.text.contains("foreign"));
                assert_eq!(note.seen, Seen::ModelOnly);
                assert!(serde_json::from_str::<Value>(&note.text).is_ok());
                for fallen in &batch.fallen {
                    assert!(!note.from.contains(&SourceRef::from(fallen)));
                    if let Some(n) = sequence(fallen) {
                        assert!(!note.text.contains(&format!("id{n}.")));
                    }
                }
            }
        }
    }
}

#[test]
fn caller_can_fill_a_large_window_outside_a_live_turn() {
    let text = "garden ".repeat(140);
    let view = load((1..=100).map(|n| line(n, &text)).collect(), vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "garden", Moment(0));
    let normal = run(recall(&view, &q)).unwrap().note.unwrap();
    assert!(normal.text.chars().count() <= Heard::MAX_CHARS);
    q.chars = 65_536;
    let wide = run(recall(&view, &q)).unwrap().note.unwrap();
    assert!((64_000..=65_536).contains(&wide.text.chars().count()));
    assert!(wide.from.len() > normal.from.len());
}

struct Delayed;
impl Judge for Delayed {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            until(
                Instant::now() + Duration::from_millis(1600),
                std::future::pending::<()>(),
            )
            .await;
            Ok(vec![1.; texts.len()])
        })
    }
}

#[test]
fn caller_deadline_can_extend_past_the_outlet_limit() {
    let view = load(vec![line(1, "garden")], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "garden", Moment(0));
    q.timeout = Duration::from_secs(4);
    q.judge = Some(&Delayed);
    let result = run(recall(&view, &q)).unwrap();
    assert_eq!(result.ranking.judge, Some(Status::Complete));
    assert!(result.note.is_some());
}

#[test]
fn timing_200k() {
    let o = owner("a");
    let view = MemoryView::default();
    let build = Instant::now();
    for chunk in 0..10 {
        let mut batch = Batch::default();
        for n in (chunk * 10_000 + 1)..=(chunk + 1) * 10_000 {
            let text = format!("Mira orchid {n}");
            let mut l = line(n, &text);
            l.session = format!("s{}", n / 100);
            let v = vec![1., f32::from(u16::try_from(n % 1000).unwrap()), 0., 1.];
            batch.said.push((l, v.clone()));
            batch.claims.push((n, claim(n, &text), v));
            batch.upto.record = n;
        }
        run(view.apply(&o, &batch)).unwrap();
    }
    let built = build.elapsed();
    let mut q = Query::new(&o, "Mira orchid in January 1970", Moment(0));
    q.vector = &[1., 0., 0., 1.];
    // This looks at what comes back from so many lines. A slow computer may take
    // longer than the usual limit, which would leave some of them out.
    q.timeout = Duration::from_secs(60);
    let start = Instant::now();
    let answer = run(recall(&view, &q)).unwrap();
    let elapsed = start.elapsed();
    let note = answer.note.unwrap();
    println!(
        "200k build={built:?} recall={elapsed:?} paths={:?} chars={}",
        answer.ranking.paths,
        note.text.chars().count()
    );
    assert_eq!(answer.ranking.paths.len(), 5);
    assert!(
        answer
            .ranking
            .paths
            .values()
            .all(|s| *s == Status::Complete)
    );
    assert!(note.text.contains("orchid"));
    assert!(note.text.chars().count() <= Heard::MAX_CHARS);
}
