// SPDX-License-Identifier: AGPL-3.0-only
mod answer;
use super::*;
use crate::mind::{
    claim::{Confidence, Moment, Ref},
    edit::{Correction, Edits},
    engine::peer::{Audience, Dreamer, Experience, Facet, Target},
    recall::MemoryView,
};
use psyche_outlets::{
    BoxFuture, Cancel, Json,
    commit::{Refusal, Step},
    outlets::SourceRef,
    past::{By, Line, Of, Past, Stretch, What},
    run::Private,
};
use serde_json::json;

#[derive(Clone)]
struct Journal(Vec<Stretch>);
impl Past for Journal {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            Ok(self
                .0
                .iter()
                .map(|s| (s.source.clone(), s.lines[0].at))
                .collect())
        })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok(self.0.iter().find(|s| &s.source == id).cloned()) })
    }
}

fn source(id: String) -> SourceRef {
    SourceRef { id, revision: 1 }
}
fn stretch(n: usize, text: &str) -> Stretch {
    Stretch {
        source: source(format!("stretch-{n}")),
        session: format!("chat-{n}"),
        lines: vec![Line {
            source: source(format!("line-{n}")),
            of: None,
            at: At(n as u64 + 1),
            utc_offset_min: None,
            what: What::Said {
                by: By::Person,
                text: text.into(),
            },
        }],
    }
}

struct Case {
    _dir: Scratch,
    seat: Arc<Seat>,
    past: Journal,
    policy: Dreamer,
}
impl Case {
    fn new(n: usize) -> Self {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let mut policy = Dreamer::new(owner(), NOW);
        policy.feelings = true;
        let past = Journal(
            [
                "I like tea for its scent.",
                "I enjoy tea because it is warm.",
                "Tea is soothing after walks.",
                "I like tea with cake.",
            ]
            .iter()
            .take(n)
            .enumerate()
            .map(|(i, text)| {
                let talk = stretch(i, text);
                policy.sessions.insert(talk.session.clone(), true);
                policy.experiences.insert(
                    Ref::from(&talk.lines[0].source),
                    Experience {
                        id: i as u64,
                        reason: 0..text.len(),
                        target: Target::Person,
                    },
                );
                talk
            })
            .collect(),
        );
        Self {
            _dir: dir,
            seat,
            past,
            policy,
        }
    }
    fn open(&self) -> Engine {
        Engine::new(
            self.seat.clone(),
            Arc::new(self.past.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        )
        .with_dreamer(self.policy.clone())
    }
    fn ask(&self, engine: &Engine) -> (Step, Private) {
        let Some(Todo::Ask(step, runs)) = block(engine.next(&self.policy.owner, NOW)).unwrap()
        else {
            panic!("missing question")
        };
        (step, *runs.first)
    }
    fn settle(&self, engine: &Engine, label: &str, answer: serde_json::Value) {
        let (step, run) = self.ask(engine);
        assert_eq!(run.label, label);
        let writer =
            crate::mind::authority::Role::Past.writer(self.seat.as_ref(), &self.policy.owner);
        let Claimed::Yours(lease) = block(writer.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
            panic!()
        };
        let rows = engine
            .read(
                &step,
                &[Asked {
                    run: &run,
                    answer: &Json(answer.to_string()),
                }],
            )
            .unwrap();
        assert!(matches!(
            block(writer.commit(lease, rows)).unwrap(),
            Committed::Written(_)
        ));
    }
    fn draw(&self, engine: &Engine) {
        for talk in &self.past.0 {
            let What::Said { text, .. } = &talk.lines[0].what else {
                panic!()
            };
            self.settle(
                engine,
                "form_draw",
                json!({"claims":[{"line":1,"text":text,"holder":"Nia","kind":"fact"}]}),
            );
        }
    }
    fn deduce(&self, engine: &Engine, facet: &str) {
        self.settle(engine,"moirai_deduce",json!({"observations":[{"kind":facet,"topic":"tea","text":"A positive response to tea."}]}));
    }
    fn induce(&self, engine: &Engine, text: &str) {
        self.settle(
            engine,
            "moirai_induce",
            json!({"patterns":[{"text":text,"confidence":"high"}]}),
        );
    }
    fn entries(&self, engine: &Engine) -> Vec<(u64, super::super::peer::PeerEntry)> {
        block(engine.peer_cards(&self.policy.owner, Audience::Answer, Moment(1000)))
            .unwrap()
            .unwrap()
            .person
            .entries
    }
}

#[test]
fn restart_resumes_induction_and_cards_never_cross_audience_or_owner() {
    let case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    let (step, run) = case.ask(&engine);
    assert_eq!(run.label, "moirai_induce");
    assert!(run.input.contains("positive response"));
    assert!(
        engine
            .read(
                &step,
                &[Asked {
                    run: &run,
                    answer: &Json("broken".into())
                }]
            )
            .is_err()
    );
    assert!(case.entries(&engine).is_empty());
    let engine = case.open();
    assert_eq!(case.ask(&engine).0, step);
    case.induce(&engine, "Enjoys tea.");
    let engine = case.open();
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    let rows = case.entries(&engine);
    assert_eq!(rows.len(), 1);
    let entry = &rows[0].1;
    assert_eq!(
        (
            &*entry.observer,
            &*entry.target,
            entry.kind,
            entry.confidence
        ),
        ("agent", "Nia", Facet::Taste, Confidence::High)
    );
    assert_eq!(entry.evidence.len(), 2);
    assert_eq!(entry.evidence[0].reason, "I like tea for its scent.");
    assert_eq!(entry.evidence[1].session, "chat-1");
    for audience in [Audience::Child, Audience::Permission] {
        assert!(
            block(engine.peer_cards(&owner(), audience, Moment(1000)))
                .unwrap()
                .is_none()
        );
    }
    for other in [
        Owner::new("app", "Bob", "agent").unwrap(),
        Owner::new("app", "Nia", "other").unwrap(),
    ] {
        assert!(
            block(engine.peer_cards(&other, Audience::Answer, Moment(1000)))
                .unwrap()
                .is_none()
        );
    }
    assert!(
        block(engine.peer_cards(&owner(), Audience::Answer, Moment(999)))
            .unwrap()
            .unwrap()
            .person
            .entries
            .is_empty()
    );
}

/// Cards are read in every workspace, so project statements never shape them.
#[test]
fn with_workspaces_only_personal_statements_reach_a_card() {
    use crate::mind::workspace::{Workspace, WorkspaceScope, Workspaces};
    struct Alpha;
    impl Workspaces for Alpha {
        fn of<'a>(
            &'a self,
            _: &'a Owner,
            lines: &'a [String],
        ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
            Box::pin(async move { Ok(vec![Workspace::from_id("alpha"); lines.len()]) })
        }
    }
    for personal in [false, true] {
        let case = Case::new(2);
        let scope = WorkspaceScope::new(Workspace::from_id("alpha").unwrap(), Arc::new(Alpha));
        let engine = case.open().with_workspace(scope);
        for talk in &case.past.0 {
            let What::Said { text, .. } = &talk.lines[0].what else {
                panic!()
            };
            let claim =
                json!({"line":1,"text":text,"holder":"Nia","kind":"fact","personal":personal});
            case.settle(&engine, "form_draw", json!({"claims":[claim]}));
        }
        if personal {
            for _ in 0..2 {
                case.deduce(&engine, "taste");
            }
            case.induce(&engine, "Enjoys tea.");
        }
        assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
        assert_eq!(case.entries(&engine).len(), usize::from(personal));
    }
}

#[test]
fn copies_relays_repeated_experiences_and_visits_cannot_create_a_pattern() {
    let mut case = Case::new(4);
    let first = case.past.0[0].lines[0].source.clone();
    case.past.0[1].lines[0].of = Some(Of::Copy(first.clone()));
    case.past.0[2].lines[0].of = Some(Of::Relay(first));
    case.policy.experiences.values_mut().last().unwrap().id = 0;
    let engine = case.open();
    case.draw(&engine);
    case.deduce(&engine, "feeling");
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    assert!(case.entries(&engine).is_empty());
    for event in case.policy.experiences.values_mut() {
        event.reason = 0..0;
    }
    assert!(block(case.open().next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn removal_rebuilds_from_independent_survivors_then_withdrawal_stops_replay() {
    let mut case = Case::new(3);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..3 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea for its scent.");
    assert_eq!(case.entries(&engine)[0].1.evidence.len(), 3);
    case.past.0.remove(0);
    let reopened = case.open();
    assert!(case.entries(&reopened).is_empty());
    let (_, run) = case.ask(&reopened);
    assert!(!run.input.contains("scent"));
    case.induce(&reopened, "Enjoys tea.");
    assert_eq!(case.entries(&reopened)[0].1.evidence.len(), 2);
    case.seat.withdraw("line-1");
    for _ in 0..2 {
        let reopened = case.open();
        assert!(case.entries(&reopened).is_empty());
        assert!(block(reopened.next(&owner(), NOW)).unwrap().is_none());
    }
}

#[test]
fn direct_correction_fences_a_late_induction() {
    let mut case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "feeling");
    }
    let (step, run) = case.ask(&engine);
    let Claimed::Yours(lease) = block(case.seat.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    let rows = engine
        .read(
            &step,
            &[Asked {
                run: &run,
                answer: &Json(
                    json!({"patterns":[{"text":"Happy","confidence":"high"}]}).to_string(),
                ),
            }],
        )
        .unwrap();
    let correction = stretch(9, "I was joking.");
    case.past.0.push(correction.clone());
    block(Edits(case.seat.clone()).correct(
        &owner(),
        &case.past,
        Correction {
            seq: 1,
            seen: step.seen.unwrap(),
            stretch: &correction.source,
            held: None,
            now: At(1001),
        },
    ))
    .unwrap();
    assert_eq!(
        block(crate::mind::authority::publish_past(
            case.seat.as_ref(),
            lease,
            rows,
            NOW,
            HOLD,
            3
        ))
        .unwrap(),
        Committed::Refused(Refusal::Changed)
    );
    let reopened = case.open();
    block(reopened.follow(&owner(), &Cancel::default())).unwrap();
    assert!(case.entries(&reopened).is_empty());
    assert!(block(reopened.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn correcting_one_of_three_reasons_does_not_resurrect_an_old_taste() {
    let mut case = Case::new(3);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..3 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    let revision = case.entries(&engine)[0].0;
    let correction = stretch(9, "I was joking. I dislike tea.");
    case.past.0.push(correction.clone());
    block(Edits(case.seat.clone()).correct(
        &owner(),
        &case.past,
        Correction {
            seq: 1,
            seen: revision,
            stretch: &correction.source,
            held: None,
            now: At(1001),
        },
    ))
    .unwrap();
    case.policy.now = At(1002);
    let reopened = case.open();
    assert!(case.entries(&reopened).is_empty());
    assert!(block(reopened.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn observation_switch_limits_receipts_and_a_session_loss_keeps_unrelated_cards() {
    let mut case = Case::new(4);
    for event in case.policy.experiences.values_mut().take(2) {
        event.target = Target::Observer;
    }
    case.policy
        .sessions
        .values_mut()
        .for_each(|allow| *allow = false);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "feeling");
    }
    case.induce(&engine, "Feels welcome.");
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    let cards = block(engine.peer_cards(&owner(), Audience::Answer, Moment(1000)))
        .unwrap()
        .unwrap();
    assert_eq!(cards.observer.entries.len(), 1);
    assert!(cards.person.entries.is_empty());
    assert_eq!(
        snapshot(&case.seat)
            .done
            .iter()
            .filter(|(_, k)| k.0.starts_with("deduce/"))
            .count(),
        2
    );
    case.policy
        .sessions
        .values_mut()
        .for_each(|allow| *allow = true);
    let engine = case.open();
    for _ in 0..2 {
        case.deduce(&engine, "relationship");
    }
    case.induce(&engine, "Shares interests.");
    assert_eq!(case.entries(&engine).len(), 1);
    case.policy.sessions.remove("chat-2");
    let cards = block(
        case.open()
            .peer_cards(&owner(), Audience::Answer, Moment(1000)),
    )
    .unwrap()
    .unwrap();
    assert_eq!(cards.observer.entries[0].1.text, "Feels welcome.");
    assert!(cards.person.entries.is_empty());
    assert!(!cards.sessions.contains(&"chat-2".to_owned()));
}

#[test]
fn independent_observers_can_disagree_about_the_same_words() {
    let mut case = Case::new(2);
    let first = case.open();
    case.draw(&first);
    for _ in 0..2 {
        case.deduce(&first, "feeling");
    }
    case.induce(&first, "Feels calm.");
    case.policy.owner = Owner::new("app", "Nia", "second").unwrap();
    let second = case.open();
    case.draw(&second);
    for _ in 0..2 {
        case.deduce(&second, "feeling");
    }
    case.induce(&second, "Feels excited.");
    assert_eq!(case.entries(&second)[0].1.text, "Feels excited.");
    case.policy.owner = owner();
    assert_eq!(case.entries(&case.open())[0].1.text, "Feels calm.");
}

#[test]
fn exhausted_induction_retries_without_a_second_deduction_or_a_false_checkpoint() {
    let mut case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    let (step, _) = case.ask(&engine);
    let writer = crate::mind::authority::Role::Past.writer(case.seat.as_ref(), &case.policy.owner);
    let Claimed::Yours(lease) = block(writer.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    assert!(matches!(
        block(writer.commit(lease, engine.give_up(&step))).unwrap(),
        Committed::Written(_)
    ));
    assert!(case.entries(&engine).is_empty());
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    case.policy.retry += 1;
    let reopened = case.open();
    case.induce(&reopened, "Enjoys tea.");
    assert!(block(reopened.next(&owner(), NOW)).unwrap().is_none());
    assert_eq!(case.entries(&reopened).len(), 1);
}

#[test]
fn an_empty_reassessment_retires_the_prior_pattern_only_from_that_time() {
    let mut case = Case::new(3);
    case.policy.sessions.remove("chat-2");
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    case.policy.sessions.insert("chat-2".into(), true);
    case.policy.now = At(1010);
    let engine = case.open();
    case.deduce(&engine, "taste");
    case.settle(&engine, "moirai_induce", json!({"patterns":[]}));
    let reopened = case.open();
    assert_eq!(case.entries(&reopened).len(), 1);
    assert!(
        block(reopened.peer_cards(&owner(), Audience::Answer, Moment(1010)))
            .unwrap()
            .unwrap()
            .person
            .entries
            .is_empty()
    );
    assert!(block(reopened.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn a_changed_reason_reopens_only_its_own_deduction() {
    let mut case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    case.policy.experiences.values_mut().next().unwrap().reason = 15..24;
    let changed = case.open();
    assert!(case.entries(&changed).is_empty());
    case.deduce(&changed, "taste");
    case.induce(&changed, "Enjoys the scent of tea.");
    assert!(
        case.entries(&case.open())[0]
            .1
            .evidence
            .iter()
            .any(|e| e.reason == "its scent")
    );
}

#[test]
fn repeat_chains_are_one_experience_even_with_different_wording() {
    use super::super::record;
    use crate::mind::claim::{Standing, Verdict};
    let mut case = Case::new(4);
    // The middle two claims are unavailable as direct witnesses.
    case.policy
        .experiences
        .retain(|_, e| e.id == 0 || e.id == 3);
    let engine = case.open();
    case.draw(&engine);
    for (a, b) in [(1, 3), (3, 5), (5, 7)] {
        let verdict = Verdict {
            earlier: Ref::from(&record(a)),
            later: Ref::from(&record(b)),
            standing: Standing::Repeats,
            boundary: None,
            learned_at: Moment(10),
        };
        let step = block(engine.ledger(&owner())).unwrap().step(
            &owner(),
            format!("compare/1/{a}/{b}"),
            verdict.rests_on(),
        );
        let Claimed::Yours(lease) = block(case.seat.claim(step, NOW, HOLD, 3)).unwrap() else {
            panic!()
        };
        let proposal = psyche_outlets::commit::Proposal {
            kind: kind::VERDICT.into(),
            at: NOW,
            body: Json(json!(verdict).to_string()),
            made_from: verdict.rests_on(),
        };
        assert!(matches!(
            block(case.seat.commit(lease, vec![proposal])).unwrap(),
            Committed::Written(_)
        ));
    }
    case.deduce(&engine, "taste");
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn an_authorized_correction_and_a_new_experience_can_reverse_a_taste() {
    let mut case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    let revision = case.entries(&engine)[0].0;
    let mut add = |id: usize, text: &str| {
        let talk = stretch(id, text);
        case.policy.sessions.insert(talk.session.clone(), true);
        case.policy.experiences.insert(
            Ref::from(&talk.lines[0].source),
            Experience {
                id: id as u64,
                reason: 0..text.len(),
                target: Target::Person,
            },
        );
        case.past.0.push(talk);
    };
    add(2, "I actually dislike the bitterness of tea.");
    add(3, "I skipped tea because it tasted bitter.");
    let corrected = block(Edits(case.seat.clone()).correct(
        &owner(),
        &case.past,
        Correction {
            seq: 1,
            seen: revision,
            stretch: &case.past.0[2].source,
            held: None,
            now: NOW,
        },
    ))
    .unwrap();
    let engine = case.open();
    assert!(case.entries(&engine).is_empty());
    let text = "I skipped tea because it tasted bitter.";
    case.settle(
        &engine,
        "form_draw",
        json!({"claims":[{"line":1,"text":text,"holder":"Nia","kind":"fact"}]}),
    );
    for _ in 0..2 {
        case.settle(
            &engine,
            "moirai_deduce",
            json!({"observations":[{"kind":"taste","topic":"tea","text":"Dislikes bitter tea."}]}),
        );
    }
    case.induce(&engine, "Dislikes bitter tea.");
    let rows = case.entries(&case.open());
    let entry = &rows[0].1;
    assert_eq!(entry.text, "Dislikes bitter tea.");
    assert_eq!(entry.evidence.len(), 2);
    assert_eq!(entry.evidence[0].claim, corrected);
    assert_eq!(entry.evidence[1].experience, 3);
}

#[test]
fn citing_two_experiences_together_does_not_make_them_repeats() {
    use crate::mind::claim::Claim;
    let case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    let mut claims = snapshot(&case.seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| serde_json::from_str::<Claim>(&r.proposal.body.0).unwrap());
    let mut joint = claims.next().unwrap();
    joint.evidence.extend(claims.next().unwrap().evidence);
    let step = block(engine.ledger(&owner())).unwrap().step(
        &owner(),
        "joint/1/test".into(),
        joint.rests_on(),
    );
    let Claimed::Yours(lease) = block(case.seat.claim(step, NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    let proposal = psyche_outlets::commit::Proposal {
        kind: kind::CLAIM.into(),
        at: NOW,
        body: Json(json!(joint).to_string()),
        made_from: joint.rests_on(),
    };
    assert!(matches!(
        block(case.seat.commit(lease, vec![proposal])).unwrap(),
        Committed::Written(_)
    ));
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    assert_eq!(case.entries(&engine)[0].1.evidence.len(), 2);
}
