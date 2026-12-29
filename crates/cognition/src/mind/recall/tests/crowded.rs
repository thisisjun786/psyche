// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::ports::Hit;

const DAY: i64 = 86_400_000;
const NOW: Moment = Moment(100 * DAY + DAY / 2);
const YESTERDAY: i64 = 99 * DAY;

fn told(text: &str, at: i64) -> Claim {
    let mut told = claim(1, text);
    (told.held, told.said_at, told.learned_at) = (Span::default(), Some(Moment(at)), Moment(at));
    told.evidence.clear();
    told
}

/// The texts of the ranked entries for one order of storage.
fn ranked(stored: &[(Claim, Vec<f32>)], question: &str, judge: Option<&dyn Judge>) -> Vec<String> {
    let numbered = (1_u64..).zip(stored);
    let batch = Batch {
        claims: numbered
            .map(|(n, (c, v))| (n, c.clone(), v.clone()))
            .collect(),
        upto: Mark {
            record: 1_000,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    let (view, o) = (MemoryView::default(), owner("a"));
    run(view.apply(&o, &batch)).unwrap();
    let mut q = Query::new(&o, question, NOW);
    q.vector = &[1., 0.];
    q.judge = judge;
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    let text = |item: &Item| match item {
        Item::Claim(n) => stored[*n as usize - 1].0.text.clone(),
        Item::Said(_) => unreachable!(),
    };
    hits.iter().map(|hit| text(&hit.item)).collect()
}

#[test]
fn a_crowded_period_keeps_its_relevant_entry_in_any_storage_order() {
    // Older entries fill the searches by words and by meaning.
    let mut others: Vec<_> = (0..300)
        .map(|n| match n % 2 {
            0 => (told(&format!("planted orchid {n}"), n * 1_000), vec![]),
            _ => (told(&format!("other flower {n}"), n * 1_000), vec![1., 0.]),
        })
        .collect();
    others.extend((0..157).map(|n| (told(&format!("chore {n}"), YESTERDAY + n), vec![0., 1.])));
    // One is found by its words and the other by its meaning.
    for (text, vector) in [
        ("planted orchid by the gate", vec![]),
        ("put a flower in the ground", vec![1., 0.2]),
    ] {
        for at in [0, 300, 401, 436, 457] {
            let mut stored = others.clone();
            stored.insert(at, (told(text, YESTERDAY + 500), vector.clone()));
            let found = ranked(&stored, "What planted orchid yesterday?", None);
            let place = found.iter().position(|t| t == text);
            assert!(
                place.is_some_and(|p| p < 12),
                "{text} stored at {at}: {place:?}"
            );
        }
    }
}

#[test]
fn many_entries_that_only_share_the_date_do_not_bury_a_topical_match() {
    let mut stored: Vec<_> = (0..120)
        .map(|n| (told(&format!("chore {n}"), YESTERDAY + n), vec![]))
        .collect();
    let topical = ["planted orchid", "orchid"];
    stored.extend(topical.map(|text| (told(text, 1_000), vec![])));
    stored.push((told("saw orchid", YESTERDAY + 500), vec![]));
    let found = ranked(&stored, "What planted orchid yesterday?", None);
    let mut first = found[..3].to_vec();
    first.sort_unstable();
    assert_eq!(first, ["orchid", "planted orchid", "saw orchid"]);
}

#[test]
fn a_period_without_a_topic_counts_all_of_its_entries_alike() {
    let hit = |id, score| Hit {
        item: Item::Claim(id),
        score,
    };
    let closest = vec![hit(1, 1.0), hit(2, 1.0), hit(4, 0.5)];
    assert_eq!(period::merge(vec![], closest.clone(), 9), closest);
    let merged = period::merge(vec![hit(9, 0.5), hit(2, 0.25)], closest, 3);
    assert_eq!(merged, [hit(9, 1.5), hit(2, 1.25), hit(1, 1.0)]);
}

/// Prefers old entries, like a reranker that never sees a date.
struct Dateless;
impl Judge for Dateless {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        let score = |t: &String| {
            let n: f32 = t.rsplit(' ').next().unwrap().parse().unwrap();
            if t.starts_with("old") { 100. - n } else { -n }
        };
        Box::pin(async move { Ok(texts.iter().map(score).collect()) })
    }
}

#[test]
fn a_judge_leaves_the_asked_period_a_bounded_share() {
    let mut stored: Vec<_> = (0..20)
        .map(|n| (told(&format!("old walk {n}"), n * 1_000), vec![1., 0.]))
        .collect();
    let order = |old: &str, new: &str| {
        let named = |kind: &str, n: &str| format!("{kind} walk {n}");
        let old = old.split(' ').map(|n| named("old", n));
        old.chain(new.split(' ').map(|n| named("new", n)))
            .collect::<Vec<_>>()
    };
    stored.extend((0..20).map(|n| (told(&format!("new walk {n}"), YESTERDAY + n), vec![1., 0.])));
    let plain = ranked(&stored, "Which walk?", Some(&Dateless));
    let asked = ranked(&stored, "Which walk yesterday?", Some(&Dateless));
    let digits = |from: i32| {
        (from..20)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    };
    // Without a period, the judge alone decides.
    assert_eq!(plain, order(&digits(0), &digits(0)));
    assert_eq!(
        asked[..13],
        [
            "old walk 0",
            "old walk 1",
            "new walk 0",
            "old walk 2",
            "old walk 3",
            "new walk 1",
            "old walk 4",
            "old walk 5",
            "new walk 2",
            "old walk 6",
            "old walk 7",
            "new walk 3",
            "old walk 8",
        ]
    );
    // Four were lifted. Everything else keeps the judge's order.
    let rest: Vec<_> = asked.iter().skip(12).cloned().collect();
    let old = (8..20).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
    assert_eq!(rest, order(&old, &digits(4)));
}

#[test]
fn a_date_never_lifts_a_suspected_injection_or_a_missing_source() {
    let hit = |id, inside, judged, prompt_injection| Ranked {
        item: Item::Claim(id),
        ranks: BTreeMap::new(),
        score: 0.,
        inside,
        judged: Some(judged),
        advice: Some(RecallAdvice {
            prompt_injection,
            ..RecallAdvice::default()
        }),
        audit: None,
    };
    let mut hits = vec![
        hit(1, false, 0.9, None),
        hit(2, false, 0.8, None),
        hit(3, false, 0.7, None),
        hit(4, false, 0.6, None),
        hit(5, true, 0.2, Some(0.9)),
        hit(6, true, 0.1, Some(0.1)),
        hit(7, true, -1., None),
    ];
    period::keep(&mut hits);
    let ids: Vec<_> = hits.iter().map(|h| h.item.clone()).collect();
    assert_eq!(ids, [1, 2, 6, 3, 4, 5, 7].map(Item::Claim));
}

#[test]
fn a_question_about_a_day_alone_counts_all_of_that_day_alike() {
    // One repeats the date, one resembles the question, others have no vector.
    let mut stored: Vec<_> = (0..30)
        .map(|n| (told(&format!("chore {n}"), YESTERDAY + n), vec![]))
        .collect();
    stored.push((told("yesterday was long", YESTERDAY + 40), vec![0., 1.]));
    stored.push((told("what I did", YESTERDAY + 41), vec![1., 0.]));
    let batch = Batch {
        claims: (1..).zip(stored).map(|(n, (c, v))| (n, c, v)).collect(),
        upto: Mark {
            record: 100,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    let (view, o) = (MemoryView::default(), owner("a"));
    run(view.apply(&o, &batch)).unwrap();
    for (question, alike) in [
        ("What did I do yesterday?", true),
        ("What happened yesterday?", true),
        ("어제 뭐 했지?", true),
        ("Which chore yesterday?", false),
    ] {
        let mut q = Query::new(&o, question, NOW);
        q.vector = &[1., 0.];
        let hits = run(recall(&view, &q)).unwrap().ranking.hits;
        assert_eq!(hits.len(), 32, "{question}");
        let first = hits.iter().all(|hit| hit.ranks[&Path::Time] == 1);
        assert_eq!(first, alike, "{question}");
    }
}

#[test]
fn the_topic_leaves_out_the_words_that_name_the_period() {
    let topic = |question| hints::topic(question, NOW, None);
    for (question, expected) in [
        (
            "What did Mira plant two weeks ago?",
            Some("What did Mira plant"),
        ),
        (
            "Which walk in March 1969 was long?",
            Some("Which walk in was long"),
        ),
        ("지난주에 산 자전거", Some("산 자전거")),
        ("What did we do last week?", None),
        ("What was I doing yesterday?", None),
        ("What else have I done today?", None),
        ("Tell me about yesterday", None),
        ("Can you please show me last week?", None),
        (
            "What did you give me yesterday?",
            Some("What did you give me"),
        ),
        ("Summarize last week", None),
        ("Can you list everything from last week?", None),
        ("What did you list yesterday?", Some("What did you list")),
        ("Yesterday, can you tell me what happened?", None),
        ("For last week, summarize everything", None),
        ("Can’t you tell me what happened yesterday?", None),
        ("Couldn't you tell us about yesterday?", None),
        ("Show me the list from yesterday", Some("me the list from")),
        ("What happened in the last week of March?", None),
        ("How was the show yesterday?", Some("How was the show")),
        (
            "Tell me about the walk yesterday",
            Some("me about the walk"),
        ),
        ("What did I do during May 2020?", None),
        ("What happened on March 3?", None),
        ("Which walk was long?", None),
    ] {
        assert_eq!(topic(question).as_deref(), expected, "{question}");
    }
}
