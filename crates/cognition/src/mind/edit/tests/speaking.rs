// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    clock,
    ports::{Judge, PortError},
    recall::{Query, TypedJudge},
};
use psys_outlets::judgment::*;
use psys_outlets::outlets::{Cx, Heard, HeardIn, Note, Outlet, Plug, PlugError};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Room for one entry with its framing.
const LEAD_CHARS: usize = 130;

// The judge runs after the hits and their evidence have been hydrated.
struct During {
    calls: AtomicUsize,
    change: Box<dyn Fn(usize) + Send + Sync>,
}

impl Judge for During {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            (self.change)(self.calls.fetch_add(1, Ordering::SeqCst));
            Ok(vec![1.; texts.len()])
        })
    }
}

fn speak(worker: Engine, change: impl Fn() + Send + Sync + 'static) -> (Vec<Note>, usize) {
    let (result, calls) = timed(worker, move |attempt| {
        if attempt == 0 {
            change();
        }
    });
    (result.unwrap(), calls)
}

fn timed(
    worker: Engine,
    change: impl Fn(usize) + Send + Sync + 'static,
) -> (Result<Vec<Note>, PlugError>, usize) {
    let _clock = clock::freeze();
    let judge = Arc::new(During {
        calls: AtomicUsize::new(0),
        change: Box::new(change),
    });
    let notes = heard(&worker.with_judge(judge.clone()));
    (notes, judge.calls.load(Ordering::SeqCst))
}

fn heard(worker: &Engine) -> Result<Vec<Note>, PlugError> {
    block(Plug::<Heard>::at(
        worker,
        &HeardIn {
            owner: owner(),
            session: "speak".into(),
            words: "Oslo orchid".into(),
        },
        &Cx {
            now: At(50),
            utc_offset_min: None,
            deadline: At(2000),
            cancel: Cancel::default(),
        },
    ))
}

#[derive(Default)]
struct Asked(std::sync::Mutex<Vec<String>>);

impl JudgmentOutlet for Asked {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        let mut asked = self.0.lock().unwrap();
        asked.extend(request.questions.iter().map(JudgmentQuestion::text));
        let answers = vec![Ok(Judgment::Noul { yes: 0.8 }); request.questions.len()];
        Box::pin(async { Ok(answers) })
    }
}

#[test]
fn typed_judge_ranks_a_live_note_by_what_the_journal_still_cites() {
    let _clock = clock::freeze();
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "orchid");
    // The seat holds the claim about Oslo, but the journal has lost its line.
    let asked = Arc::new(Asked::default());
    let scope = JudgmentScope {
        owner: owner(),
        visibility_scope: "private".into(),
        reference_timestamp: At(50),
        source_revision: 1,
        model_path: "dedicated".into(),
        deadline: At(2000),
    };
    let visible = Query::new(&owner(), "Oslo orchid", Moment(50)).scope;
    let judge = Arc::new(TypedJudge::new(asked.clone(), scope, visible, 0.6));
    // A note with room for one entry shows which one leads.
    let leading = |engine: Engine| {
        let engine = engine.with_recall_limits(LEAD_CHARS, Default::default());
        heard(&engine).unwrap()[0].text.clone()
    };
    assert!(leading(f.follow().0).contains("Oslo"));
    let lead = leading(f.follow().0.with_judge(judge.clone()));
    assert!(lead.contains("orchid") && !lead.contains("Oslo"), "{lead}");
    let notes = heard(&f.follow().0.with_judge(judge)).unwrap();
    assert!(notes[0].text.contains("orchid") && notes[0].text.contains("Oslo"));
    let asked = asked.0.lock().unwrap();
    assert_eq!(asked.len(), 8);
    assert!(asked.iter().all(|p| p.contains("Passage: \"Ada: orchid\"")));
}

#[test]
fn deadline_during_refresh_cannot_deliver_the_stale_note() {
    let f = setup(Kind::Fact);
    let worker = f.follow().0;
    let follower = worker.clone();
    let (result, calls) = timed(worker, move |attempt| {
        if attempt == 0 {
            f.correct().unwrap();
            block(follower.follow(&owner(), &Cancel::default())).unwrap();
        }
        // Each attempt alone fits. Together they exceed the shared deadline.
        clock::advance(std::time::Duration::from_millis(Heard::LIMIT_MS / 2 + 1));
    });
    assert_eq!(calls, 2);
    // The second search was late too. What it had found holds the correction.
    let notes = result.unwrap();
    assert!(notes[0].text.contains("서울"), "{}", notes[0].text);
    assert_eq!(notes[0].text.matches("Oslo").count(), 1);
    assert!(notes[0].text.contains("mistaken belief"));
}

#[test]
fn unrelated_commit_preserves_the_exact_note_without_a_second_search() {
    let f = setup(Kind::Fact);
    let (baseline, calls) = speak(f.follow().0, || {});
    assert_eq!(calls, 1);
    assert_eq!(baseline.len(), 1);
    assert!(baseline[0].text.contains("Oslo"));
    let mut other = f.list().claims.remove(0).claim;
    other.text = "Pine trees".into();
    other.about.clear();
    other.relation = None;
    other.evidence[0].line = Ref::from(&source("pine"));
    let worker = f.follow().0;
    let follower = worker.clone();
    let seat = f.seat.clone();
    let (notes, calls) = speak(worker, move || {
        write(
            &*seat,
            "unrelated",
            vec![Proposal {
                kind: kind::CLAIM.into(),
                at: At(4),
                made_from: other.rests_on(),
                body: Json(serde_json::to_string(&other).unwrap()),
            }],
        );
        block(follower.follow(&owner(), &Cancel::default())).unwrap();
    });
    assert_eq!(notes, baseline);
    assert_eq!(calls, 1);
}

#[test]
fn a_verdict_touching_a_delivered_claim_refreshes_the_note() {
    let f = setup(Kind::Fact);
    let worker = f.follow().0;
    let follower = worker.clone();
    let (notes, calls) = speak(worker, move || {
        f.correct().unwrap();
        block(follower.follow(&owner(), &Cancel::default())).unwrap();
    });
    assert_eq!(calls, 2);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("mistaken belief") && notes[0].text.contains("서울"));
}

#[test]
fn concurrent_withdrawal_preserves_the_independent_match() {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "orchid");
    let worker = f.follow().0;
    let follower = worker.clone();
    let seat = f.seat.clone();
    let (notes, calls) = speak(worker, move || {
        seat.withdraw("first").unwrap();
        block(follower.follow(&owner(), &Cancel::default())).unwrap();
    });
    assert_eq!(calls, 2);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("orchid") && !notes[0].text.contains("Oslo"));
    assert!(!notes[0].from.contains(&record(1)));
}

#[test]
fn a_correction_during_ranking_requires_no_separate_follower() {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "Seoul");
    let (notes, calls) = speak(f.follow().0, move || {
        f.correct().unwrap();
    });
    assert_eq!(calls, 2);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Seoul"));
}

#[test]
fn a_new_question_cannot_resurface_an_interpretation_of_a_corrected_value() {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "Seoul");
    write(&*f.seat, "think/1/reading", vec![reading(&f)]);
    let (old, _) = speak(f.follow().0, || {});
    assert!(old[0].text.contains("enjoys living in Oslo"));
    block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 2))).unwrap();
    let (notes, _) = speak(f.follow().0, || {});
    assert!(notes[0].text.contains("Seoul"));
    assert!(!notes[0].text.contains("enjoys living in Oslo"));
}

#[test]
fn unrelated_unprojected_records_do_not_exhaust_note_retries() {
    let f = setup(Kind::Fact);
    let (baseline, _) = speak(f.follow().0, || {});
    let (notes, calls) = timed(f.follow().0, move |attempt| {
        let method = crate::mind::hypothesis::Method::Suggest {
            text: "Offer a walk".into(),
            sources: vec![1],
            hypothesis: None,
        };
        write(
            &*f.seat,
            &format!("method/1/{attempt}"),
            vec![method.proposal(At(10))],
        );
    });
    assert_eq!(notes.unwrap(), baseline);
    assert_eq!(calls, 1);
}
