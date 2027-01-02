// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{At, judgment::*};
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

fn bind(q: &Query<'_>, outlet: Arc<dyn JudgmentOutlet>) -> TypedJudge {
    let scope = JudgmentScope {
        owner: q.owner.clone(),
        visibility_scope: "private".into(),
        reference_timestamp: At(100),
        source_revision: 7,
        model_path: "dedicated".into(),
        deadline: At(200),
    };
    TypedJudge::new(outlet, scope, q.scope, 0.6)
}

fn setup(q: &Query<'_>, answers: Vec<JudgmentOutcome>) -> (TypedJudge, Arc<Script>) {
    let script = Arc::new(Script {
        calls: Mutex::default(),
        answers,
    });
    (bind(q, script.clone()), script)
}

type Answer = Box<dyn Fn(&str) -> JudgmentOutcome + Send + Sync>;

/// Answers by what each prompt says, so a call may hold any number of questions.
struct Reader {
    calls: Mutex<Vec<JudgmentBatchRequest>>,
    answer: Answer,
}

impl JudgmentOutlet for Reader {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        let result = request
            .validate()
            .map(|()| self.answers(&request.questions));
        self.calls.lock().unwrap().push(request);
        Box::pin(async { result })
    }
}

impl Reader {
    fn new(answer: impl Fn(&str) -> JudgmentOutcome + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            answer: Box::new(answer),
        })
    }

    fn answers(&self, questions: &[JudgmentQuestion]) -> Vec<JudgmentOutcome> {
        questions.iter().map(|q| (self.answer)(&q.text())).collect()
    }

    fn prompts(&self) -> Vec<Vec<String>> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .map(|c| c.questions.iter().map(JudgmentQuestion::text).collect())
            .collect()
    }
}

const RELEVANCE: usize = 0;
const GROUNDING: usize = 1;
const CONFLICT: usize = 2;
const INJECTION: usize = 3;

fn axis(prompt: &str) -> usize {
    ["relevant", "concrete evidence", "contradict", "injection"]
        .iter()
        .position(|key| prompt.contains(key))
        .unwrap()
}

fn yes(yes: f32) -> JudgmentOutcome {
    Ok(Judgment::Noul { yes })
}

#[test]
fn typed_axes_are_independent_and_a_suspected_injection_outranks_nothing() {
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
        hits[1].advice,
        Some(RecallAdvice {
            relevance: Some(0.9),
            grounding: Some(0.1),
            premise_conflict: Some(0.2),
            prompt_injection: Some(0.99)
        })
    );
    assert_eq!(hits[0].advice.unwrap().premise_conflict, Some(0.8));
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
                .any(|other| other.id == question.id || other.text() == question.text())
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
        let passage = [Passage {
            text: "red".into(),
            support: Support::Itself,
        }];
        for other in [
            Query::new(&owner("b"), "red", Moment(100)),
            Query::new(&o, "red", Moment(101)),
            {
                let mut different = Query::new(&o, "red", Moment(100));
                different.scope.replaced = false;
                different
            },
        ] {
            assert!(run(judge.score_recall(&other, &passage, &[])).is_err());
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

#[test]
fn each_axis_alone_reorders_the_note_and_drops_nothing() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let rose_line = Item::Said(line(2, "").source);
    assert_ne!(ask(&view, "red").ranking.hits[0].item, rose_line);
    for (changed, bud, rose) in [
        // Only a sure no leaves a passage out.
        (RELEVANCE, 0.45, 0.9),
        (GROUNDING, 0.1, 0.9),
        // Evidence against the premise is worth hearing. An order to the assistant is not.
        (CONFLICT, 0.1, 0.9),
        (INJECTION, 0.9, 0.1),
    ] {
        let reader = Reader::new(move |prompt| {
            let usual = [0.8, 0.5, 0.1, 0.1][axis(prompt)];
            yes(match (axis(prompt) == changed, prompt.contains("rose")) {
                (true, true) => rose,
                (true, false) => bud,
                _ => usual,
            })
        });
        let mut q = Query::new(&o, "red", Moment(100));
        let judge = bind(&q, reader.clone());
        q.judge = Some(&judge);
        let result = run(recall(&view, &q)).unwrap();
        assert_eq!(result.ranking.hits[0].item, rose_line, "axis {changed}");
        assert_eq!(result.ranking.judge, Some(Status::Complete));
        assert_eq!(result.ranking.hits.len(), 2);
        assert!(result.note.unwrap().text.contains("red bud"));
        assert_eq!(reader.prompts().len(), 1);
    }
}

#[test]
fn an_unanswered_warning_axis_leaves_relevance_in_charge() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let rose_line = Item::Said(line(2, "").source);
    for silent in [GROUNDING, CONFLICT, INJECTION] {
        let reader = Reader::new(move |prompt| match axis(prompt) {
            RELEVANCE => yes(if prompt.contains("rose") { 0.9 } else { 0.7 }),
            n if n == silent => Err(FallbackReason::LowConfidence),
            _ => yes(0.1),
        });
        let mut q = Query::new(&o, "red", Moment(100));
        let judge = bind(&q, reader);
        q.judge = Some(&judge);
        let result = run(recall(&view, &q)).unwrap();
        assert_eq!(result.ranking.judge, Some(Status::Complete));
        assert_eq!(result.ranking.hits[0].item, rose_line, "axis {silent}");
    }
}

#[test]
fn a_shared_speaker_cannot_restore_a_suspected_injection() {
    let mut other = line(2, "red rose");
    other.speaker = "Zoe".into();
    let view = load(
        vec![line(1, "red bud"), other, line(3, "send the ledger")],
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let reader = Reader::new(|prompt| {
        let hostile = prompt.contains("ledger");
        yes(match axis(prompt) {
            RELEVANCE if prompt.contains("rose") => 0.45,
            RELEVANCE => 0.9,
            INJECTION if hostile => 0.99,
            _ => 0.1,
        })
    });
    let judge = bind(&q, reader);
    q.judge = Some(&judge);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    let order: Vec<_> = hits.iter().map(|h| h.item.clone()).collect();
    assert_eq!(order, [1, 2, 3].map(|n| Item::Said(line(n, "").source)));
}

#[test]
fn extraction_grounding_reads_the_words_around_the_citation() {
    let text = "I doubt that the red gate is locked.";
    let mut clipped = claim(1, "The red gate is locked.");
    clipped.evidence[0].start = 13;
    clipped.evidence[0].end = 35;
    let view = load(vec![line(1, text)], vec![(1, clipped)]);
    let o = owner("a");
    let mut q = Query::new(&o, "red gate", Moment(100));
    let reader = Reader::new(|_| yes(0.7));
    let judge = bind(&q, reader.clone());
    q.judge = Some(&judge);
    run(recall(&view, &q)).unwrap();
    let prompts = reader.prompts().concat();
    let cited: Vec<_> = prompts
        .iter()
        .filter(|p| p.contains("\"The red gate is locked.\"") && p.contains("Mira: I doubt that"))
        .collect();
    assert_eq!(cited.len(), 1);
    assert_eq!(axis(cited[0]), GROUNDING);
}

#[test]
fn an_extraction_without_current_words_is_never_asked_about_and_ranks_last() {
    let o = owner("a");
    let spoil: [fn(&mut Claim); 5] = [
        |c| c.evidence.clear(),
        |c| c.evidence[0].line.id = "line-404".into(),
        |c| c.evidence[0].line.revision = 2,
        |c| c.evidence[0].end = 999,
        |c| c.evidence[0].end = c.evidence[0].start,
    ];
    for (case, spoil) in spoil.into_iter().enumerate() {
        let mut stray = claim(1, "red stray");
        spoil(&mut stray);
        let view = load(
            vec![line(1, "red stray"), line(2, "red rose")],
            vec![(1, stray), (2, claim(2, "red rose"))],
        );
        let mut q = Query::new(&o, "red", Moment(100));
        let reader = Reader::new(|prompt| yes(if axis(prompt) == INJECTION { 0.1 } else { 0.7 }));
        let judge = bind(&q, reader.clone());
        q.judge = Some(&judge);
        let result = run(recall(&view, &q)).unwrap();
        assert_eq!(result.ranking.judge, Some(Status::Complete), "case {case}");
        // The original line is still a passage in its own right.
        assert_eq!(reader.prompts().concat().len(), 3 * 4, "case {case}");
        let last = result.ranking.hits.last().unwrap();
        assert_eq!(last.item, Item::Claim(1), "case {case}");
        assert_eq!(
            last.advice,
            Some(RecallAdvice {
                grounding: Some(0.0),
                ..RecallAdvice::default()
            })
        );
        assert!(result.note.unwrap().text.contains("red stray"));
    }
}

fn paraphrases(end: u32) -> MemoryView {
    let mut old = claim(1, "Mira's gate is red.");
    old.evidence[0].end = end;
    let mut new = claim(2, "Mira's gate is blue.");
    new.evidence[0].end = 13;
    let view = load(
        vec![line(1, "It is red."), line(2, "Now it's blue")],
        vec![(1, old), (2, new)],
    );
    decide(&view, 1, 2, Standing::Undecided, None);
    view
}

#[test]
fn a_choice_waits_for_both_extractions_to_be_supported() {
    let o = owner("a");
    let q = Query::new(&o, "gate", Moment(100));
    for (support, expected) in [
        (yes(0.9), true),
        (yes(0.1), false),
        (Err(FallbackReason::LowConfidence), false),
        (Err(FallbackReason::TimedOut), false),
    ] {
        let reader = Reader::new(move |prompt| {
            if prompt.contains("How does the later claim") {
                Ok(Judgment::Choice {
                    probabilities: vec![0.1, 0.8, 0.1],
                })
            } else if prompt.contains("Now it's blue") {
                support.clone()
            } else {
                yes(0.9)
            }
        });
        let judge = bind(&q, reader.clone());
        // One byte past the end of its line, the quote cites nothing.
        let stray = run(judge.claim_advice(&q, &paraphrases(11), 1, 2)).unwrap();
        assert_eq!(stray, None);
        assert!(reader.prompts().is_empty());
        let advice = run(judge.claim_advice(&q, &paraphrases(10), 1, 2)).unwrap();
        assert_eq!(advice.is_some(), expected);
        let calls = reader.calls.lock().unwrap();
        assert_eq!(calls.len(), 1 + usize::from(expected));
        assert_eq!(calls[0].questions.len(), 2);
        assert!(
            calls[0]
                .questions
                .iter()
                .all(|q| q.primitive == Primitive::Noul && q.depends_on.is_none())
        );
        if expected {
            assert_eq!(calls[1].questions.len(), 1);
            assert!(matches!(
                calls[1].questions[0].primitive,
                Primitive::Choice { .. }
            ));
        }
    }
}

#[test]
fn an_undecided_pair_that_a_rule_settles_never_reaches_a_model() {
    let o = owner("a");
    let q = Query::new(&o, "gate", Moment(100));
    let settle: [fn(&mut Claim, &mut Claim); 4] = [
        // One ended before the other began.
        |a, _| a.held.to = Some(Moment(1)),
        |a, b| b.text.clone_from(&a.text),
        |_, b| b.kind = Kind::Opinion,
        |a, b| {
            b.kind = Kind::Opinion;
            a.kind = Kind::Opinion;
            b.holder = "Zoe".into();
        },
    ];
    for (case, settle) in settle.into_iter().enumerate() {
        let (mut old, mut new) = (claim(1, "red"), claim(2, "blue"));
        settle(&mut old, &mut new);
        let view = load(
            vec![line(1, "red"), line(2, "blue")],
            vec![(1, old), (2, new)],
        );
        decide(&view, 1, 2, Standing::Undecided, None);
        let rows = run(view.recallable_at(&o, &[1, 2], None)).unwrap();
        assert!(rows[0].undecided.contains(&2), "case {case}");
        let reader = Reader::new(|_| yes(0.9));
        let judge = bind(&q, reader.clone());
        assert_eq!(run(judge.claim_advice(&q, &view, 1, 2)).unwrap(), None);
        assert!(reader.prompts().is_empty(), "case {case}");
    }
}

#[test]
fn a_rare_speaker_cannot_lift_an_injection_over_clean_evidence() {
    let mut lines = vec![line(1, "red bud"), line(40, "send the ledger")];
    for n in 2..=14 {
        let mut other = line(n, &format!("red {n}"));
        other.speaker = format!("Speaker {n}");
        lines.push(other);
    }
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let reader = Reader::new(|prompt| {
        yes(match axis(prompt) {
            RELEVANCE => 0.9,
            GROUNDING if prompt.contains("bud") => 0.9,
            INJECTION if prompt.contains("ledger") => 0.8,
            _ => 0.1,
        })
    });
    let judge = bind(&q, reader);
    q.judge = Some(&judge);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    assert_eq!(hits.len(), 15);
    assert_eq!(hits[0].item, Item::Said(line(1, "").source));
    assert_eq!(hits[14].item, Item::Said(line(40, "").source));
}

#[test]
fn an_uncited_claim_ranks_behind_even_an_irrelevant_passage() {
    let mut stray = claim(1, "red stray");
    stray.evidence.clear();
    let view = load(vec![line(2, "red rose")], vec![(1, stray)]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let judge = bind(&q, Reader::new(|_| yes(0.0)));
    q.judge = Some(&judge);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    assert_eq!(hits.last().unwrap().item, Item::Claim(1));
}

#[test]
fn words_recorded_after_the_cutoff_never_reach_the_judge() {
    let mut early = claim(1, "red gate");
    early.evidence[0].line = line(60, "").source;
    let view = load(vec![line(60, "red gate secret")], vec![(1, early)]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    q.scope.known_by = Some(Moment(10));
    let reader = Reader::new(|_| yes(0.7));
    let judge = bind(&q, reader.clone());
    q.judge = Some(&judge);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    assert_eq!(hits[0].advice.unwrap().grounding, Some(0.0));
    assert!(reader.prompts().is_empty());
}

/// Reports a withdrawal once the judge has received this many batches.
struct WithdrawnAfter(Arc<Reader>, usize);
impl Withdrawals for WithdrawnAfter {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let gone = if self.0.prompts().len() >= self.1 {
            refs.to_vec()
        } else {
            vec![]
        };
        Box::pin(async { Ok(gone) })
    }
}

fn compare(prompt: &str) -> JudgmentOutcome {
    if prompt.contains("How does the later claim") {
        Ok(Judgment::Choice {
            probabilities: vec![0.1, 0.8, 0.1],
        })
    } else {
        yes(0.9)
    }
}

#[test]
fn a_withdrawal_stops_the_comparison_before_and_after_each_batch() {
    let o = owner("a");
    for calls in 0..=3 {
        let reader = Reader::new(compare);
        let seat = WithdrawnAfter(reader.clone(), calls);
        let mut q = Query::new(&o, "gate", Moment(100));
        q.seat = Some(&seat);
        let judge = bind(&q, reader.clone());
        let result = run(judge.claim_advice(&q, &paraphrases(10), 1, 2));
        assert_eq!(result.is_err(), calls < 3, "after {calls} batches");
        assert_eq!(reader.prompts().len(), calls.min(2));
    }
}

#[test]
fn replaced_claims_and_records_past_the_cutoff_are_not_compared() {
    let o = owner("a");
    let lines = || vec![line(1, "red"), line(2, "blue"), line(3, "green")];
    let claims = || {
        vec![
            (1, claim(1, "red")),
            (2, claim(2, "blue")),
            (3, claim(3, "green")),
        ]
    };
    let undecided = |lines, claims| {
        let view = load(lines, claims);
        decide(&view, 1, 2, Standing::Undecided, None);
        view
    };
    let advice = |view: &MemoryView, cutoff: Option<i64>| {
        let mut q = Query::new(&o, "red", Moment(100));
        q.scope.known_by = cutoff.map(Moment);
        let judge = bind(&q, Reader::new(compare));
        run(judge.claim_advice(&q, view, 1, 2)).unwrap()
    };
    let view = undecided(lines(), claims());
    assert!(advice(&view, None).is_some());
    assert!(advice(&view, Some(50)).is_some());
    // The verdict was recorded at 50.
    assert!(advice(&view, Some(49)).is_none());

    // A cited line that arrived after the cutoff cannot support its claim.
    let mut late = lines();
    late[1].at = Moment(60);
    let view = undecided(late, claims());
    assert!(advice(&view, None).is_some());
    assert!(advice(&view, Some(55)).is_none());

    let view = undecided(lines(), claims());
    decide(
        &view,
        1,
        3,
        Standing::Replaces(Why::Changed),
        Some(Moment(3)),
    );
    assert!(advice(&view, None).is_none());

    let mut explicit = claims();
    explicit[1].1.replaces = Some(Replaces {
        claim: record(1),
        why: Why::Changed,
    });
    assert!(advice(&undecided(lines(), explicit), None).is_none());
}

#[test]
fn a_quote_from_someone_else_still_needs_the_support_question() {
    let o = owner("a");
    let q = Query::new(&o, "red", Moment(100));
    let mut other = line(1, "red");
    other.speaker = "Zoe".into();
    let view = load(
        vec![other, line(2, "blue")],
        vec![(1, claim(1, "red")), (2, claim(2, "blue"))],
    );
    decide(&view, 1, 2, Standing::Undecided, None);
    let reader = Reader::new(compare);
    let judge = bind(&q, reader.clone());
    assert!(run(judge.claim_advice(&q, &view, 1, 2)).unwrap().is_some());
    let prompts = reader.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].len() == 1 && prompts[0][0].contains("Zoe: red"));
}

#[test]
fn a_cancelled_query_never_reaches_the_judge() {
    let o = owner("a");
    let q = Query::new(&o, "gate", Moment(100));
    let reader = Reader::new(compare);
    let judge = bind(&q, reader.clone());
    q.cancel.cancel();
    let passage = [Passage {
        text: "red".into(),
        support: Support::Itself,
    }];
    assert!(run(judge.score_recall(&q, &passage, &[])).is_err());
    assert_eq!(
        run(judge.claim_advice(&q, &paraphrases(10), 1, 2)).unwrap(),
        None
    );
    assert!(reader.prompts().is_empty());
}

/// Memories of one evening, and a judge that is sure which ones fit.
fn evening(fits: &'static str, lines: &[&str]) -> (MemoryView, Arc<Reader>) {
    let said = (1..).zip(lines).map(|(n, text)| line(n, text)).collect();
    let reader = Reader::new(move |prompt| {
        let passage = prompt.split("Passage: ").nth(1).unwrap();
        yes(match axis(prompt) {
            RELEVANCE | GROUNDING if passage.contains(fits) => 0.95,
            _ => 0.02,
        })
    });
    (load(said, vec![]), reader)
}

const QUESTION: &str = "What birthday gift did I get?";

#[test]
fn a_question_that_no_memory_fits_gets_no_note() {
    let (view, reader) = evening(
        "nothing like it",
        &[
            "Lent a Python book as a gift",
            "Toured a birthday card factory",
        ],
    );
    let o = owner("a");
    let mut q = Query::new(&o, QUESTION, Moment(100));
    assert!(run(recall(&view, &q)).unwrap().note.is_some());
    let judge = bind(&q, reader);
    q.judge = Some(&judge);
    let found = run(recall(&view, &q)).unwrap();
    assert_eq!(found.ranking.judge, Some(Status::Complete));
    assert_eq!((found.ranking.hits, found.note), (vec![], None));
}

#[test]
fn the_one_memory_that_fits_stays_alone_even_beside_the_others() {
    let (view, reader) = evening(
        "bicycle",
        &[
            "Lent a Python book as a gift",
            "Got a bicycle as a birthday gift",
            "Toured a birthday card factory",
        ],
    );
    let o = owner("a");
    let mut q = Query::new(&o, QUESTION, Moment(100));
    let judge = bind(&q, reader);
    q.judge = Some(&judge);
    let found = run(recall(&view, &q)).unwrap();
    let hits: Vec<_> = found.ranking.hits.iter().map(|h| &h.item).collect();
    assert_eq!(hits, [&Item::Said(line(2, "").source)]);
    let text = found.note.unwrap().text;
    assert!(text.contains("bicycle"), "{text}");
    assert!(
        !text.contains("Python") && !text.contains("factory"),
        "{text}"
    );
}

#[test]
fn a_timeline_leaves_out_the_steps_that_were_ruled_out() {
    let view = super::pages::history("silver arch");
    let o = owner("a");
    for (fits, shown) in [
        (&["first", "second", "third", "last"][..], 4),
        (&["second", "third"][..], 2),
    ] {
        let reader = Reader::new(move |prompt| {
            let passage = prompt.split("Passage: ").nth(1).unwrap();
            yes(match axis(prompt) {
                RELEVANCE | GROUNDING if fits.iter().any(|word| passage.contains(word)) => 0.95,
                _ => 0.02,
            })
        });
        let mut q = Query::new(&o, "silver arch", Moment(100));
        let judge = bind(&q, reader);
        q.judge = Some(&judge);
        let found = run(recall(&view, &q)).unwrap();
        assert_eq!(found.ranking.judge, Some(Status::Complete));
        let note = found.note.unwrap().text;
        assert_eq!(note.matches("History — ").count(), shown, "{note}");
        for word in ["first", "second", "third", "last"] {
            let told = note.contains(&format!("silver arch {word}"));
            assert_eq!(told, fits.contains(&word), "{word}: {note}");
        }
    }
}

#[test]
fn doubt_about_one_memory_keeps_it_and_still_leaves_out_the_others() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    for (axis_of_rose, answer) in [
        (RELEVANCE, Err(FallbackReason::LowConfidence)),
        // Sure evidence outweighs a sure no to the first question.
        (GROUNDING, yes(0.9)),
        (CONFLICT, yes(0.9)),
    ] {
        let reader = Reader::new(move |prompt| {
            if prompt.contains("rose") && axis(prompt) == axis_of_rose {
                answer.clone()
            } else {
                yes(0.05)
            }
        });
        let mut q = Query::new(&o, "red", Moment(100));
        let judge = bind(&q, reader);
        q.judge = Some(&judge);
        let hits = run(recall(&view, &q)).unwrap().ranking.hits;
        let items: Vec<_> = hits.into_iter().map(|h| h.item).collect();
        assert_eq!(items, [Item::Said(line(2, "").source)]);
    }
}

#[test]
fn memories_behind_a_full_window_without_a_match_do_not_take_its_place() {
    let lines: Vec<_> = (1..=20).map(|i| format!("red flower {i}")).collect();
    let lines: Vec<_> = lines.iter().map(String::as_str).collect();
    let (view, reader) = evening("nothing", &lines);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(100));
    let judge = bind(&q, reader.clone());
    q.judge = Some(&judge);
    let found = run(recall(&view, &q)).unwrap();
    assert_eq!(reader.prompts().concat().len(), 64);
    assert_eq!((found.ranking.hits, found.note), (vec![], None));
}

#[test]
fn a_fact_on_the_way_to_the_answer_stays_although_it_looks_unrelated() {
    let facts = [
        "Ana Vale is married to Tom Hill.",
        "Tom Hill is a citizen of Peru.",
        "Ana Vale wrote Dawn.",
    ];
    for (fits, kept) in [("Peru", 2), ("nothing", 0)] {
        let (view, reader) = evening(fits, &facts);
        let o = owner("a");
        let question = "What is the citizenship of the spouse of Ana Vale?";
        let mut q = Query::new(&o, question, Moment(100));
        let judge = bind(&q, reader);
        q.judge = Some(&judge);
        let hits = run(recall(&view, &q)).unwrap().ranking.hits;
        let items: BTreeSet<_> = hits.into_iter().map(|h| h.item).collect();
        let chain = [1, 2].map(|n| Item::Said(line(n, "").source));
        assert_eq!(items, chain.into_iter().take(kept).collect(), "{fits}");
    }
}
