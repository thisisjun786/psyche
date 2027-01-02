// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Confidence, Moment, Ref},
    edit::{Correction, Edits},
    engine::{
        peer::{Audience, Dreamer, Experience, Facet, Support},
        record,
    },
    recall::MemoryView,
};
use psys_outlets::{
    BoxFuture, Cancel, Json,
    commit::{Proposal, Refusal, Step, StepKey},
    outlets::{Cx, Note, Opening, OpeningIn, Plug, SourceRef},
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
                policy.sessions.insert(talk.session.clone());
                policy.experiences.insert(
                    Ref::from(&talk.lines[0].source),
                    Experience {
                        id: i as u64,
                        reason: 0..text.len(),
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
    case.deduce(&engine, "taste");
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
    case.seat.withdraw("line-1").unwrap();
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
        case.deduce(&engine, "taste");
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
                    json!({"patterns":[{"text":"Enjoys tea.","confidence":"high"}]}).to_string(),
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
fn a_session_that_loses_its_permission_takes_only_its_own_cards() {
    let mut case = Case::new(4);
    let engine = case.open();
    case.draw(&engine);
    for topic in ["tea", "tea", "cake", "cake"] {
        case.settle(
            &engine,
            "moirai_deduce",
            json!({"observations":[{"kind":"taste","topic":topic,"text":"Likes it."}]}),
        );
    }
    for text in ["Enjoys cake.", "Enjoys tea."] {
        case.induce(&engine, text);
    }
    assert_eq!(case.entries(&engine).len(), 2);
    case.policy.sessions.remove("chat-2");
    let cards = block(
        case.open()
            .peer_cards(&owner(), Audience::Answer, Moment(1000)),
    )
    .unwrap()
    .unwrap();
    let left: Vec<_> = cards.person.entries.iter().map(|(_, e)| &*e.text).collect();
    assert_eq!(left, ["Enjoys tea."]);
    assert!(!cards.sessions.contains(&"chat-2".to_owned()));
}

#[test]
fn independent_observers_can_disagree_about_the_same_words() {
    let mut case = Case::new(2);
    let first = case.open();
    case.draw(&first);
    for _ in 0..2 {
        case.deduce(&first, "taste");
    }
    case.induce(&first, "Drinks it to calm down.");
    case.policy.owner = Owner::new("app", "Nia", "second").unwrap();
    let second = case.open();
    case.draw(&second);
    for _ in 0..2 {
        case.deduce(&second, "taste");
    }
    case.induce(&second, "Drinks it to wake up.");
    assert_eq!(case.entries(&second)[0].1.text, "Drinks it to wake up.");
    case.policy.owner = owner();
    assert_eq!(
        case.entries(&case.open())[0].1.text,
        "Drinks it to calm down."
    );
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
    case.policy.sessions.insert("chat-2".into());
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
        let proposal = Proposal {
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
        case.policy.sessions.insert(talk.session.clone());
        case.policy.experiences.insert(
            Ref::from(&talk.lines[0].source),
            Experience {
                id: id as u64,
                reason: 0..text.len(),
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
    let proposal = Proposal {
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

#[test]
fn a_correction_or_a_withdrawal_drops_the_card() {
    for correct in [true, false] {
        let mut case = Case::new(2);
        let engine = case.open();
        case.draw(&engine);
        for _ in 0..2 {
            case.deduce(&engine, "taste");
        }
        case.induce(&engine, "Enjoys tea.");
        let seen = case.entries(&engine)[0].0;
        if correct {
            let correction = stretch(9, "I was joking.");
            case.past.0.push(correction.clone());
            block(Edits(case.seat.clone()).correct(
                &owner(),
                &case.past,
                Correction {
                    seq: 1,
                    seen,
                    stretch: &correction.source,
                    held: None,
                    now: At(1001),
                },
            ))
            .unwrap();
        } else {
            case.seat.withdraw("line-1").unwrap();
        }
        assert!(case.entries(&engine).is_empty());
        assert!(case.entries(&case.open()).is_empty());
    }
}

#[test]
fn only_a_trait_or_a_taste_can_be_asked_for_or_saved() {
    let case = Case::new(1);
    let engine = case.open();
    case.draw(&engine);
    let (step, run) = case.ask(&engine);
    let schema: serde_json::Value = serde_json::from_str(&run.shape.schema.0).unwrap();
    assert_eq!(
        schema["properties"]["observations"]["items"]["properties"]["kind"]["enum"],
        json!(["trait", "taste"])
    );
    for kind in ["feeling", "relationship"] {
        let answer = json!({"observations":[{"kind":kind,"topic":"tea","text":"Close."}]});
        let answer = Json(answer.to_string());
        let asked = Asked {
            run: &run,
            answer: &answer,
        };
        assert!(engine.read(&step, &[asked]).is_err());
    }
}

/// Write what an earlier version left on the receipt stream.
fn earlier(case: &Case, key: &str, kind: &str, body: serde_json::Value, basis: Vec<SourceRef>) {
    let step = Step {
        owner: owner(),
        engine: NAME.into(),
        seen: None,
        key: StepKey(key.into()),
        basis: basis.clone(),
    };
    let Claimed::Yours(lease) = block(case.seat.claim(step, NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    let row = Proposal {
        at: NOW,
        kind: kind.into(),
        body: Json(body.to_string()),
        made_from: basis,
    };
    assert!(matches!(
        block(case.seat.commit(lease, vec![row])).unwrap(),
        Committed::Written(_)
    ));
}

#[test]
fn moods_closeness_and_self_views_of_an_earlier_version_are_passed_over() {
    let case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    let claims: Vec<_> = snapshot(&case.seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| r.seq)
        .collect();
    for (target, facet) in [
        ("Nia", "feeling"),
        ("Nia", "relationship"),
        ("agent", "trait"),
        ("agent", "feeling"),
    ] {
        let supports: Vec<_> = claims
            .iter()
            .enumerate()
            .map(|(i, claim)| {
                let line = source(format!("line-{i}"));
                let mut support = json!({"claim":claim,"deduction":0,"line":Ref::from(&line),
                    "session":format!("chat-{i}"),"reason":"I like tea","experience":i});
                let mut basis = vec![record(*claim), line];
                basis.sort();
                earlier(
                    &case,
                    &format!("deduce/1/{target}/{facet}/{i}/0"),
                    kind::DEDUCTION,
                    json!({"target":target,"support":support,
                        "observation":{"kind":facet,"topic":"tea","text":"Warm."}}),
                    basis.clone(),
                );
                let seq = snapshot(&case.seat).rows.last().unwrap().seq;
                support["deduction"] = json!(seq);
                basis.push(record(seq));
                (support, basis)
            })
            .collect();
        let (supports, basis): (Vec<_>, Vec<_>) = supports.into_iter().unzip();
        let mut basis = basis.concat();
        basis.sort();
        earlier(
            &case,
            &format!("induce/1/{target}/{facet}/0"),
            kind::PEER,
            json!({"observer":"agent","target":target,"kind":facet,"topic":"tea",
                "text":"Feels close.","confidence":"high","learned_at":1000,"evidence":supports}),
            basis,
        );
    }
    // Nothing old stops replay, dreaming or a card, in a clean process too.
    let engine = case.open();
    assert!(case.entries(&engine).is_empty());
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys tea.");
    for engine in [engine, case.open()] {
        block(engine.follow(&owner(), &Cancel::default())).unwrap();
        assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
        let entries = case.entries(&engine);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1.text, "Enjoys tea.");
    }
    // A damaged record is still an error, not an old one.
    earlier(
        &case,
        "induce/1/broken/0",
        kind::PEER,
        json!({"observer":"agent","target":"Nia","kind":"taste"}),
        vec![source("line-0".into())],
    );
    assert!(block(case.open().follow(&owner(), &Cancel::default())).is_err());
}

#[test]
fn a_receipt_that_settled_only_the_trait_leaves_just_the_taste_to_ask() {
    let case = Case::new(1);
    let engine = case.open();
    case.draw(&engine);
    let (step, _) = case.ask(&engine);
    let (key, attempt) = step.key.0.rsplit_once('/').unwrap();
    earlier(
        &case,
        &format!("{key}/traits/{attempt}"),
        kind::LEFT_OUT,
        json!({"deductions":[]}),
        step.basis.clone(),
    );
    let engine = case.open();
    let (_, run) = case.ask(&engine);
    let schema: serde_json::Value = serde_json::from_str(&run.shape.schema.0).unwrap();
    assert_eq!(
        schema["properties"]["observations"]["items"]["properties"]["kind"]["enum"],
        json!(["taste"])
    );
    case.deduce(&engine, "taste");
    assert!(block(case.open().next(&owner(), NOW)).unwrap().is_none());
}

fn world(case: &mut Case) -> Vec<u64> {
    let world = Owner::new("app", "Nia", "world").unwrap();
    block(case.seat.start("world")).unwrap();
    (0..2)
        .map(|i| {
            let step = Step {
                owner: world.clone(),
                engine: "world".into(),
                seen: None,
                key: StepKey(format!("meet/{i}")),
                basis: vec![],
            };
            let Claimed::Yours(lease) = block(case.seat.claim(step, NOW, HOLD, 3)).unwrap() else {
                panic!()
            };
            let what = "Shared tea at the garden.";
            let row = Proposal {
                at: At(1),
                kind: "life_close".into(),
                made_from: vec![],
                body: Json(json!({"kind":"close","what":what}).to_string()),
            };
            let Committed::Written(ids) = block(case.seat.commit(lease, vec![row])).unwrap() else {
                panic!()
            };
            case.policy.witnessed(
                Ref::from(&case.past.0[i].lines[0].source),
                (ids[0], At(1)),
                true,
                what.into(),
            );
            ids[0]
        })
        .collect()
}

#[test]
fn withdrawing_a_line_keeps_the_world_event_and_removing_a_session_hides_the_card() {
    let mut case = Case::new(2);
    world(&mut case);
    let world = Owner::new("app", "Nia", "world").unwrap();
    let events = || block(case.seat.read("world", &world, 0, 10)).unwrap();
    let before = events();
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        assert!(
            case.ask(&engine).1.input.contains(
                r#""witnessed_event":{"fiction":true,"what":"Shared tea at the garden."}"#
            )
        );
        case.deduce(&engine, "taste");
    }
    case.induce(&engine, "Enjoys sharing tea.");
    let entry = &case.entries(&engine)[0].1;
    let events_cited: Vec<_> = entry.evidence.iter().map(|e| e.world_record).collect();
    assert_eq!(events_cited[0], Some(before[0].seq));
    assert!(entry.evidence.iter().all(|e| e.fiction));
    // A record from before the mark cites the same event, and reads the same.
    let mut old = json!(entry.evidence[0]);
    assert_eq!(old["fiction"].take(), json!(true));
    old.as_object_mut().unwrap().remove("fiction");
    let old: Support = serde_json::from_value(old).unwrap();
    assert_eq!(old, entry.evidence[0]);
    let mut removed = case.policy.clone();
    removed.sessions.clear();
    let hidden = case.open().with_dreamer(removed);
    assert!(case.entries(&hidden).is_empty());
    case.seat.withdraw("line-0").unwrap();
    assert!(case.entries(&case.open()).is_empty());
    assert_eq!(before, events());
}

#[test]
fn a_world_event_withdrawn_in_flight_fences_the_deduction() {
    let mut case = Case::new(2);
    let ids = world(&mut case);
    let engine = case.open();
    case.draw(&engine);
    let who = owner();
    let (step, run) = case.ask(&engine);
    let writer = crate::mind::authority::Role::Past.writer(case.seat.as_ref(), &who);
    let Claimed::Yours(lease) = block(writer.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    for id in &ids {
        case.seat.withdraw(&format!("record:{id}")).unwrap();
    }
    let answer = Json(
        json!({"observations": [
            {"kind":"taste","topic":"tea","text":"Enjoyed the garden."}
        ]})
        .to_string(),
    );
    let rows = engine
        .read(
            &step,
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
        .unwrap();
    let result = block(writer.commit(lease, rows)).unwrap();
    assert_eq!(result, Committed::Refused(Refusal::Withdrawn));
}

#[test]
fn withdrawing_a_world_event_erases_what_was_derived_from_it() {
    let mut case = Case::new(2);
    let ids = world(&mut case);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.settle(
            &engine,
            "moirai_deduce",
            json!({"observations":[{"kind":"trait","topic":"tea","text":"Enjoyed the garden."}]}),
        );
    }
    case.induce(&engine, "Recalls the garden.");
    for id in &ids {
        case.seat.withdraw(&format!("record:{id}")).unwrap();
    }
    assert!(case.entries(&case.open()).is_empty());
    let left: Vec<_> = snapshot(&case.seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.body.0.contains("the garden"))
        .map(|r| (r.seq, r.proposal.kind, r.proposal.made_from))
        .collect();
    assert!(left.is_empty());
}

fn opening(engine: &Engine) -> Vec<Note> {
    let input = OpeningIn {
        owner: owner(),
        session: "new".into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    block(Plug::<Opening>::at(engine, &input, &cx)).unwrap()
}

#[test]
fn a_card_forms_with_no_list_and_opens_the_next_conversation() {
    let mut case = Case::new(2);
    case.policy = Dreamer::every(owner());
    let engine = case.open();
    case.draw(&engine);
    assert!(opening(&engine).iter().all(|n| !n.text.contains("person")));
    case.deduce(&engine, "taste");
    // The second call hears how the first one named the topic.
    let (_, run) = case.ask(&engine);
    let asked: serde_json::Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(asked["known_topics"], json!(["tea"]));
    case.deduce(&engine, "taste");
    case.induce(&engine, "Enjoys tea.");
    let engine = case.open();
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    let (seq, entry) = case.entries(&engine).pop().unwrap();
    let card = &opening(&engine)[0];
    let data: serde_json::Value = serde_json::from_str(&card.text).unwrap();
    assert_eq!(
        data["person"],
        json!([{"kind":"taste","text":"Enjoys tea.","confidence":"high"}])
    );
    // It goes with the words it rests on.
    for source in [record(seq), SourceRef::from(&entry.evidence[0].line)] {
        assert!(card.from.contains(&source));
    }
    case.seat.withdraw("line-1").unwrap();
    assert!(
        opening(&case.open())
            .iter()
            .all(|n| !n.text.contains("Enjoys tea."))
    );
}

#[test]
fn two_statements_of_one_line_are_one_witness() {
    let mut case = Case::new(0);
    let text = "I like tea. Tea warms me.";
    case.past.0.push(stretch(0, text));
    case.policy = Dreamer::every(owner());
    let engine = case.open();
    case.settle(
        &engine,
        "form_draw",
        json!({"claims":[
            {"line":1,"text":"I like tea.","holder":"Nia","kind":"opinion"},
            {"line":1,"text":"Tea warms me.","holder":"Nia","kind":"opinion"}]}),
    );
    for _ in 0..2 {
        case.deduce(&engine, "taste");
    }
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    assert!(case.entries(&engine).is_empty());
}
