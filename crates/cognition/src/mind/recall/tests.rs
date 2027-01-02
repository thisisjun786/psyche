// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Claim, Kind, Quote, Relation, Replaces, Span, Standing, Verdict, Why},
    ports::{Batch, Mark, PortError, RankJudge, Rerank, Said},
};
use psys_outlets::outlets::Seen;
use serde_json::Value;
use std::{
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
};

mod assembly;
mod chains;
mod crowded;
mod deadlines;
mod late;
mod live;
mod pages;
mod present;
mod properties;
mod rendering;
mod repeats;
mod typed;
mod usage;
mod window;

struct Signal(thread::Thread);
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

pub(super) fn run<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(Signal(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let start = Instant::now();
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "missing wake");
        thread::park_timeout(Duration::from_secs(30));
    }
}

fn owner(agent: &str) -> Owner {
    Owner::new("desk", "reader", agent).unwrap()
}

fn line(n: u64, text: &str) -> Said {
    Said {
        of: None,
        utc_offset_min: None,
        source: Ref {
            id: format!("line-{n}"),
            revision: 1,
        },
        session: "s".into(),
        place: n,
        speaker: "Mira".into(),
        person: false,
        other: false,
        at: Moment(i64::try_from(n).unwrap()),
        text: text.into(),
    }
}

fn claim(n: u64, text: &str) -> Claim {
    let source = line(n, text);
    Claim {
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind: Kind::Fact,
        holder: source.speaker,
        origin: None,
        text: text.into(),
        relation: None,
        about: vec!["Mira".into()],
        held: Span {
            from: Some(Moment(source.at.0 - 1)),
            to: None,
        },
        said_at: Some(source.at),
        utc_offset_min: source.utc_offset_min,
        held_utc_offset_min: None,
        learned_at: source.at,
        fiction: false,
        evidence: vec![Quote {
            line: source.source,
            start: 0,
            end: text.len().try_into().unwrap(),
        }],
        derived_from: vec![],
        replaces: None,
    }
}

fn load(lines: Vec<Said>, claims: Vec<(u64, Claim)>) -> MemoryView {
    let view = MemoryView::default();
    let batch = Batch {
        said: lines.into_iter().map(|l| (l, vec![0., 1.])).collect(),
        claims: claims
            .into_iter()
            .map(|(n, c)| (n, c, vec![1., 0.]))
            .collect(),
        upto: Mark {
            record: 100,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    run(view.apply(&owner("a"), &batch)).unwrap();
    view
}

fn ask(view: &MemoryView, question: &str) -> Recall {
    run(recall(view, &Query::new(&owner("a"), question, Moment(0)))).unwrap()
}

fn decide(
    view: &MemoryView,
    earlier: u64,
    later: u64,
    standing: Standing,
    boundary: Option<Moment>,
) {
    let seq = run(view.mark(&owner("a"))).unwrap().record + 3;
    run(view.apply(
        &owner("a"),
        &Batch {
            verdicts: vec![(
                seq,
                Verdict {
                    earlier: record(earlier),
                    later: record(later),
                    standing,
                    boundary,
                    learned_at: Moment(50),
                },
            )],
            upto: Mark {
                record: seq,
                withdrawal: 0,
            },
            ..Batch::default()
        },
    ))
    .unwrap();
}

#[test]
fn stored_offsets_distinguish_unknown_from_explicit_utc() {
    let legacy = serde_json::to_value(claim(1, "cedar")).unwrap();
    assert!(legacy.get("utc_offset_min").is_none());
    for field in ["confidence", "visibility", "revision_state"] {
        assert!(legacy.get(field).is_none());
    }
    for offset in [None, Some(0), Some(-210), Some(345)] {
        let mut body = legacy.clone();
        if let Some(minutes) = offset {
            body["utc_offset_min"] = Value::from(minutes);
        }
        let restored: Claim = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), body);
    }
}

#[test]
fn reference_satisfies_view_contract() {
    run(assert_view(
        &MemoryView::default(),
        &owner("a"),
        &owner("b"),
    ));
}

#[test]
fn local_yesterday_ranks_by_the_askers_calendar() {
    let mut earlier = line(1, "first");
    earlier.at = Moment(1_709_110_000_000);
    let mut later = line(2, "second");
    later.at = Moment(1_709_200_000_000);
    later.utc_offset_min = Some(-210);
    let view = load(vec![earlier, later], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "yesterday", Moment(1_709_236_800_000));
    for (offset, id) in [(None, 1), (Some(540), 2)] {
        q.utc_offset_min = offset;
        let found = run(recall(&view, &q)).unwrap();
        assert_eq!(found.ranking.hits[0].item, Item::Said(line(id, "").source));
    }
}

#[test]
fn a_note_dates_the_report_and_its_interval_on_their_own_calendars() {
    // Noted for 2024-02-28 in UTC, corrected at 00:30 on 2024-03-01 at UTC+9.
    let mut edited = claim(1, "Mira works in the orchard.");
    edited.held.from = Some(Moment(1_709_078_400_000));
    edited.said_at = Some(Moment(1_709_220_600_000));
    edited.utc_offset_min = Some(540);
    edited.held_utc_offset_min = Some(0);
    let view = load(vec![line(1, &edited.text)], vec![(1, edited)]);
    let o = owner("a");
    let found = run(recall(
        &view,
        &Query::new(&o, "orchard", Moment(1_709_300_000_000)),
    ))
    .unwrap();
    let text = found.note.unwrap().text;
    assert!(
        text.contains(r#""said":"2024-03-01T00:30+09:00""#),
        "{text}"
    );
    assert!(text.contains(r#""since":"2024-02-28""#), "{text}");
}

#[test]
fn temporal_hint_does_not_filter_words_or_links() {
    let view = load(
        vec![line(1, "orchid"), line(2, "iris")],
        vec![(4, claim(1, "orchid"))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "Mira orchid in 1960", Moment(0));
    q.vector = &[1., 0.];
    let answer = run(recall(&view, &q)).unwrap();
    assert_eq!(answer.ranking.hits[0].item, Item::Claim(4));
    assert_eq!(answer.ranking.hits[0].ranks.len(), 5);
    assert_eq!(answer, run(recall(&view, &q)).unwrap());
    assert!(answer.note.unwrap().text.contains("orchid"));
}

#[test]
fn time_vote_promotes_todays_fact_over_the_three_path_winner() {
    let today = 86_400_001;
    let mut earlier = claim(1, "red orchid");
    let newer = claim(today, "blue orchid");
    earlier.held.to = newer.held.from;
    let now = newer.learned_at;
    let view = load(
        vec![line(1, &earlier.text), line(today, &newer.text)],
        vec![(1, earlier), (2, newer)],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "Mira orchid", now);
    q.vector = &[1., 0.];
    // Only the newer fact and its source line fit in the two nearest time slots.
    q.per_path = 2;
    let baseline = run(recall(&view, &q)).unwrap().ranking;
    assert_eq!(baseline.hits[0].item, Item::Claim(1));
    assert_eq!(baseline.hits[1].item, Item::Claim(2));
    // Two searches, and the first entry to cover the question. Both facts
    // are about Mira, so the links do not prefer either.
    assert!((baseline.hits[0].score - (3.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-12);
    assert_eq!(baseline.hits[0].ranks[&Path::Links], 2);
    for path in [Path::Meaning, Path::Words] {
        assert_eq!(baseline.hits[0].ranks[&path], 1);
        assert_eq!(baseline.hits[1].ranks[&path], 2);
    }
    assert_eq!(baseline.hits[1].ranks[&Path::Links], 2);

    q.question = "Mira orchid today";
    let ranked = run(recall(&view, &q)).unwrap().ranking;
    assert_eq!(ranked.paths[&Path::Time], Status::Complete);
    let winner = &ranked.hits[0];
    assert_eq!(winner.item, Item::Claim(2));
    let mut expected = baseline.hits[1].ranks.clone();
    expected.insert(Path::Time, 1);
    // It is also the first to cover the question now.
    expected.insert(Path::Cover, 1);
    assert_eq!(winner.ranks, expected);
    assert!((winner.score - (3.0 / 62.0 + 2.0 / 61.0)).abs() < 1e-12);
    let mut earlier = baseline.hits[0].ranks.clone();
    earlier.remove(&Path::Cover);
    assert_eq!(ranked.hits[1].item, baseline.hits[0].item);
    assert_eq!(ranked.hits[1].ranks, earlier);
    assert_eq!(ranked, run(recall(&view, &q)).unwrap().ranking);
}

struct Score(Vec<f32>);
impl Judge for Score {
    fn score<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

#[test]
fn judge_reorders_text_and_invalid_scores_leave_fusion_intact() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(0));
    let judge = Score(vec![0., 1.]);
    q.judge = Some(&judge);
    // Rank decides what fits. Time decides the order of what is shown.
    let ranked = run(recall(&view, &q)).unwrap();
    assert_eq!(ranked.ranking.hits[0].item, Item::Said(line(2, "").source));
    let text = ranked.note.unwrap().text;
    assert!(text.find("red bud") < text.find("red rose"));
    q.chars = 110;
    let tight = run(recall(&view, &q)).unwrap().note.unwrap().text;
    assert!(tight.contains("red rose") && !tight.contains("red bud"));
    q.chars = Heard::MAX_CHARS;
    let bad = Score(vec![f32::NAN]);
    q.judge = Some(&bad);
    let fallback = run(recall(&view, &q)).unwrap();
    assert!(matches!(fallback.ranking.judge, Some(Status::Failed(_))));
    assert_eq!(fallback.note, ask(&view, "red").note);
}

#[test]
fn a_judge_that_cannot_read_a_memory_leaves_the_fused_order() {
    /// Would turn every order around.
    struct English;
    impl Rerank for English {
        fn name(&self) -> &str {
            "english"
        }
        fn cap(&self) -> usize {
            32
        }
        fn reads(&self, query: &str, documents: &[String]) -> bool {
            query.is_ascii() && documents.iter().all(|text| text.is_ascii())
        }
        fn rerank<'a>(
            &'a self,
            _: &'a str,
            documents: &'a [String],
            _: Option<usize>,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Vec<psys_outlets::Ranked>, PortError>> {
            assert!(documents.len() <= 32);
            assert!(documents.iter().all(|text| text.is_ascii()));
            let places = (0..documents.len()).zip((0_u8..).map(f32::from));
            let places = places.map(|(index, score)| psys_outlets::Ranked { index, score });
            let mut ranking: Vec<_> = places.collect();
            ranking.reverse();
            Box::pin(async { Ok(ranking) })
        }
    }
    let english = RankJudge(Arc::new(English));
    let o = owner("a");
    for (lines, question, skipped) in [
        (["빨간 장미를 심었다", "빨간 장미"], "빨간 장미", true),
        (["red rose", "red 장미"], "red rose", true),
        (["red rose", "red bud"], "red rose", false),
    ] {
        let lines = (1..).zip(lines).map(|(n, text)| line(n, text)).collect();
        let view = load(lines, vec![]);
        let mut q = Query::new(&o, question, Moment(0));
        let plain = run(recall(&view, &q)).unwrap();
        q.judge = Some(&english);
        let judged = run(recall(&view, &q)).unwrap();
        let skip = judged.ranking.judge == Some(Status::Skipped);
        assert_eq!(skip, skipped, "{question}");
        assert_eq!(judged.ranking.hits == plain.ranking.hits, skipped);
        assert!(!skipped || judged.note == plain.note);
    }
    // Only the best matches are compared. The model refuses more than its cap.
    let view = load((1..=40).map(|n| line(n, "red rose")).collect(), vec![]);
    let mut q = Query::new(&o, "red rose", Moment(0));
    q.judge = Some(&english);
    let ranking = run(recall(&view, &q)).unwrap().ranking;
    assert_eq!(ranking.judge, Some(Status::Complete));
    assert!(ranking.hits.len() > 32);
    assert_eq!(
        ranking
            .hits
            .iter()
            .filter(|hit| hit.judged.is_some())
            .count(),
        32
    );
}

#[test]
fn trace_follows_indirect_roots_and_only_earlier_versions_across_gaps() {
    let mut page = claim(2, "digest");
    page.evidence.clear();
    page.derived_from = vec![record(3)];
    let later = claim(6, "later");
    let view = load(
        (1..=6).map(|i| line(i, "line")).collect(),
        vec![
            (1, claim(1, "old")),
            (3, claim(4, "root")),
            (8, page),
            (12, later),
        ],
    );
    decide(
        &view,
        1,
        8,
        Standing::Replaces(Why::Changed),
        Some(Moment(1)),
    );
    decide(
        &view,
        8,
        12,
        Standing::Replaces(Why::Changed),
        Some(Moment(5)),
    );
    let t = run(trace(&view, &owner("a"), 8)).unwrap();
    assert_eq!(t.versions.iter().map(|k| k.seq).collect::<Vec<_>>(), [1, 8]);
    assert_eq!(t.bases[0].seq, 3);
    assert_eq!(
        t.lines.iter().map(|l| l.place).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
}

#[test]
fn trace_keeps_the_support_of_a_predecessor_with_several_successors() {
    let view = load(
        [1, 5, 9, 13].map(|i| line(i, "line")).into(),
        [(1, 1), (2, 5), (3, 9), (4, 13)]
            .map(|(id, place)| (id, claim(place, "line")))
            .into(),
    );
    for (old, new) in [(1, 2), (1, 3), (3, 4)] {
        decide(&view, old, new, Standing::Replaces(Why::Changed), None);
    }
    let t = run(trace(&view, &owner("a"), 4)).unwrap();
    assert_eq!(
        t.versions.iter().map(|k| k.seq).collect::<Vec<_>>(),
        [1, 3, 4]
    );
    let supported = |place| t.lines.iter().any(|l| l.source == line(place, "").source);
    assert!([1, 9, 13].into_iter().all(supported));
}

struct Withdrawn(Ref);
impl Withdrawals for Withdrawn {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async {
            Ok(refs
                .iter()
                .filter(|s| Ref::from(*s) == self.0)
                .cloned()
                .collect())
        })
    }
}

#[test]
fn stale_view_or_cancellation_cannot_deliver_a_note() {
    let view = load(
        vec![line(1, "red"), line(2, "next")],
        vec![(7, claim(1, "red"))],
    );
    let o = owner("a");
    for id in [record(7), line(1, "").source, line(2, "").source] {
        let mut q = Query::new(&o, "red", Moment(0));
        let seat = Withdrawn(id);
        q.seat = Some(&seat);
        assert!(run(recall(&view, &q)).is_err());
    }
    let q = Query::new(&o, "red", Moment(0));
    q.cancel.cancel();
    assert!(run(recall(&view, &q)).is_err());
}
