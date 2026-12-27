// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::{At, judgment::*};
use std::sync::Mutex;

struct Script {
    calls: Mutex<Vec<JudgmentBatchRequest>>,
    answers: Vec<JudgmentOutcome>,
}

impl JudgmentOutlet for Script {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        std::num::NonZeroUsize::new(8)
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        self.calls.lock().unwrap().push(request);
        Box::pin(async { Ok(self.answers.clone()) })
    }
}

fn setup(q: &Query<'_>, answers: Vec<JudgmentOutcome>) -> (TypedJudge, Arc<Script>) {
    let script = Arc::new(Script {
        calls: Mutex::default(),
        answers,
    });
    let scope = JudgmentScope {
        owner: q.owner.clone(),
        visibility_scope: "private".into(),
        reference_timestamp: At(100),
        source_revision: 7,
        model_path: "dedicated".into(),
        deadline: At(200),
    };
    (TypedJudge::new(script.clone(), scope, q.scope, 0.6), script)
}

#[test]
fn typed_axes_are_independent_and_only_relevance_orders_hits() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let (judge, script) = setup(
        &q,
        [0.1, 0.9, 0.8, 0.2, 0.9, 0.1, 0.2, 0.99]
            .map(|yes| Ok(Judgment::Noul { yes }))
            .into(),
    );
    q.judge = Some(&judge);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].advice,
        Some(RecallAdvice {
            relevance: Some(0.9),
            grounding: Some(0.1),
            premise_conflict: Some(0.2),
            prompt_injection: Some(0.99)
        })
    );
    assert_eq!(hits[1].advice.unwrap().premise_conflict, Some(0.8));
    let calls = script.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let batch = &calls[0].questions;
    assert_eq!(batch.len(), 8);
    for (i, question) in batch.iter().enumerate() {
        assert_eq!(question.primitive, Primitive::Noul);
        assert_eq!(question.scope.owner, o);
        assert_eq!(question.depends_on, None);
        assert!(
            !batch[..i]
                .iter()
                .any(|other| other.id == question.id || other.prompt == question.prompt)
        );
    }
}

#[test]
fn typed_fallback_preserves_fusion_and_mismatches_never_dispatch() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let q = Query::new(&o, "red", Moment(100));
    let fused = run(recall(&view, &q)).unwrap();
    for reason in [
        FallbackReason::Unconfigured,
        FallbackReason::TimedOut,
        FallbackReason::LowConfidence,
    ] {
        let mut answers = vec![Ok(Judgment::Noul { yes: 0.9 }); 8];
        answers[4] = Err(reason);
        let (judge, script) = setup(&q, answers);
        let mut bound = Query::new(&o, "red", Moment(100));
        bound.judge = Some(&judge);
        let fallback = run(recall(&view, &bound)).unwrap();
        assert_eq!(
            fallback.ranking.hits[1].advice.unwrap().prompt_injection,
            Some(0.9)
        );
        assert_eq!(fallback.ranking.hits[1].advice.unwrap().relevance, None);
        for (mut hit, original) in fallback.ranking.hits.into_iter().zip(&fused.ranking.hits) {
            hit.advice = None;
            assert_eq!(&hit, original);
        }
        assert_eq!(fallback.note, fused.note);
        assert!(run(judge.score("red", &["red".into()], &q.cancel)).is_err());
        for other in [
            Query::new(&owner("b"), "red", Moment(100)),
            Query::new(&o, "red", Moment(101)),
            {
                let mut different = Query::new(&o, "red", Moment(100));
                different.scope.replaced = false;
                different
            },
        ] {
            assert!(run(judge.score_recall(&other, &["red".into()])).is_err());
        }
        assert_eq!(script.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn typed_choice_needs_two_unresolved_sourced_claims() {
    let o = owner("a");
    let q = Query::new(&o, "red", Moment(100));
    let (judge, script) = setup(
        &q,
        vec![Ok(Judgment::Choice {
            probabilities: vec![0.1, 0.8, 0.1],
        })],
    );
    for (standing, sourced) in [
        (Standing::Repeats, true),
        (Standing::Undecided, false),
        (Standing::Undecided, true),
    ] {
        let mut second = claim(2, "blue");
        if !sourced {
            second.evidence.clear();
        }
        let view = load(
            vec![line(1, "red"), line(2, "blue")],
            vec![(1, claim(1, "red")), (2, second)],
        );
        decide(&view, 1, 2, standing, None);
        let result = run(judge.claim_advice(&q, &view, 1, 2)).unwrap();
        assert_eq!(
            result,
            (standing == Standing::Undecided && sourced).then_some(ClaimAdvice {
                conflict: 0.1,
                update: 0.8,
                unclear: 0.1
            })
        );
    }
    let calls = script.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].questions.len(), 1);
    assert_eq!(
        calls[0].questions[0].primitive,
        Primitive::Choice {
            options: ["conflict", "update", "unclear"].map(String::from).into()
        }
    );
}

#[test]
fn missing_original_line_prevents_claim_advice() {
    let o = owner("a");
    let q = Query::new(&o, "red", Moment(100));
    let (judge, script) = setup(&q, vec![]);
    let view = load(
        vec![line(1, "red")],
        vec![(1, claim(1, "red")), (2, claim(2, "blue"))],
    );
    decide(&view, 1, 2, Standing::Undecided, None);
    assert_eq!(run(judge.claim_advice(&q, &view, 1, 2)).unwrap(), None);
    assert!(script.calls.lock().unwrap().is_empty());
}

#[test]
fn verdict_direction_survives_reextraction_in_reverse_record_order() {
    let o = owner("a");
    let q = Query::new(&o, "red", Moment(100));
    let (judge, script) = setup(
        &q,
        vec![Ok(Judgment::Choice {
            probabilities: vec![0.1, 0.8, 0.1],
        })],
    );
    let view = load(
        vec![line(1, "red"), line(2, "blue")],
        vec![(2, claim(1, "red")), (1, claim(2, "blue"))],
    );
    decide(&view, 2, 1, Standing::Undecided, None);
    assert!(run(judge.claim_advice(&q, &view, 1, 2)).unwrap().is_none());
    assert!(run(judge.claim_advice(&q, &view, 2, 1)).unwrap().is_some());
    assert_eq!(script.calls.lock().unwrap().len(), 1);
}

#[test]
fn interactive_reranking_keeps_the_tail_and_fits_one_send() {
    let view = load(
        (1..=20)
            .map(|i| line(i, &format!("red flower {i}")))
            .collect(),
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let baseline = run(recall(&view, &q)).unwrap();
    let (judge, script) = setup(&q, vec![Ok(Judgment::Noul { yes: 0.9 }); 8]);
    q.judge = Some(&judge);
    let result = run(recall(&view, &q)).unwrap();
    assert_eq!(script.calls.lock().unwrap()[0].questions.len(), 8);
    assert_eq!(result.ranking.hits.len(), 20);
    assert_eq!(result.ranking.hits[2..], baseline.ranking.hits[2..]);
}
