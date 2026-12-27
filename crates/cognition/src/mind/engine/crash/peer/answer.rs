// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::engine::{peer::AnswerCards, record};

const AT: Moment = Moment(1000);
const DAY: i64 = 86_400_000;

fn answer(engine: &Engine, question: &str, feelings: bool) -> Option<AnswerCards> {
    block(engine.answer_cards(&owner(), question, AT, feelings)).unwrap()
}

fn pattern(kind: &str) -> (Case, Engine) {
    let case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, kind);
    }
    case.induce(&engine, "Finds tea comforting.");
    (case, engine)
}

#[test]
fn answer_separates_perspectives_and_guards_each_revision_without_quoting_reasons() {
    let mut case = Case::new(4);
    for event in case.policy.experiences.values_mut().take(2) {
        event.target = Target::Observer;
    }
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..4 {
        case.deduce(&engine, "trait");
    }
    // Induction groups are ordered by target ("Nia" before "agent").
    case.induce(&engine, "Enjoys tea with snacks.");
    case.induce(&engine, "Notices the scent of tea.");
    let raw = block(engine.peer_cards(&owner(), Audience::Answer, AT))
        .unwrap()
        .unwrap();
    let material = answer(&engine, "Tea?", false).unwrap();
    assert!(material.quotes_entry("enjoys tea with snacks!"));
    assert!(!material.quotes_entry("I might have a cup."));
    let input = &material.input;
    assert_eq!(input["as_of"], 1000);
    assert_eq!(
        input["sessions"],
        json!(["chat-0", "chat-1", "chat-2", "chat-3"])
    );
    assert_eq!(input["observer"]["target"], "agent");
    assert_eq!(input["person"]["target"], "Nia");
    assert_eq!(
        input["observer"]["entries"][0]["text"],
        "Notices the scent of tea."
    );
    assert_eq!(
        input["person"]["entries"][0]["text"],
        "Enjoys tea with snacks."
    );
    let mut expected = Vec::new();
    for (key, card) in [("observer", raw.observer), ("person", raw.person)] {
        let [(revision, entry)] = card.entries.as_slice() else {
            panic!()
        };
        assert_eq!(input[key]["observer"], "agent");
        assert_eq!(input[key]["entries"].as_array().unwrap().len(), 1);
        assert_eq!(input[key]["entries"][0]["revision"], *revision);
        assert_eq!(input[key]["entries"][0]["confidence"], "high");
        expected.push(record(*revision));
        for support in &entry.evidence {
            assert!(!material.input.to_string().contains(&support.reason));
            expected.extend([
                record(support.claim),
                record(support.deduction),
                SourceRef::from(&support.line),
            ]);
        }
    }
    expected.sort();
    assert_eq!(material.sources, expected);
    assert_eq!(Some(material), answer(&case.open(), "TEA", false));
}

#[test]
fn traits_still_require_a_matching_topic_owner_and_knowledge_cutoff() {
    let (_case, engine) = pattern("trait");
    for question in ["steam", "team", "A quarrel?", ""] {
        assert!(answer(&engine, question, true).is_none(), "{question}");
    }
    assert!(
        block(engine.answer_cards(&owner(), "tea", Moment(999), true))
            .unwrap()
            .is_none()
    );
    let other = Owner::new("app", "Nia", "other").unwrap();
    assert!(
        block(engine.answer_cards(&other, "tea", AT, true))
            .unwrap()
            .is_none()
    );
    assert!(
        block(engine.answer_cards(&owner(), "tea", Moment(i64::MAX), false))
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_whole_topic_matches_across_case_but_an_unrelated_quarrel_stays_private() {
    let mut case = Case::new(4);
    for (i, text) in [
        "I like café noir for the aroma.",
        "I like café noir because it is strong.",
        "The quarrel hurt because I was ignored.",
        "I was upset after the quarrel because I felt alone.",
    ]
    .iter()
    .enumerate()
    {
        let talk = stretch(i, text);
        case.policy
            .experiences
            .get_mut(&Ref::from(&talk.lines[0].source))
            .unwrap()
            .reason = 0..text.len();
        case.past.0[i] = talk;
    }
    let engine = case.open();
    case.draw(&engine);
    for (kind, topic, text) in [
        ("taste", "café noir", "Likes black coffee."),
        ("feeling", "quarrel", "Was hurt."),
    ] {
        for _ in 0..2 {
            case.settle(
                &engine,
                "moirai_deduce",
                json!({"observations":[{"kind":kind,"topic":topic,"text":text}]}),
            );
        }
    }
    case.induce(&engine, "Enjoys black coffee.");
    case.induce(&engine, "Hurt by the quarrel.");
    for question in [
        "café",
        "noir",
        "cafÉ noirish",
        "café au lait noir",
        "black coffee",
    ] {
        assert!(answer(&engine, question, true).is_none(), "{question}");
    }
    let material = answer(&engine, "More CAFÉ NOIR?", true).unwrap();
    assert!(material.input.to_string().contains("Enjoys black coffee."));
    assert!(!material.input.to_string().contains("quarrel"));
    assert!(!material.sources.contains(&source("line-2".into())));
    assert_eq!(material.sources.len(), 7);
    assert!(answer(&engine, "quarrel?", true).is_some());
}

#[test]
fn feelings_require_opt_in_and_fade_without_changing_the_saved_interpretation() {
    for kind in ["taste", "feeling", "relationship"] {
        let (case, engine) = pattern(kind);
        let before = case.entries(&engine);
        let read = |days, enabled| {
            block(engine.answer_cards(&owner(), "tea", Moment(AT.0 + days * DAY), enabled)).unwrap()
        };
        assert!(read(0, false).is_none());
        let strength = |days| {
            let input = read(days, true).unwrap().input;
            let entry = &input["person"]["entries"][0];
            assert_eq!(entry["kind"], kind);
            assert_eq!(entry["confidence"], "high");
            entry["strength"].as_u64().unwrap()
        };
        assert_eq!(strength(0), 100);
        assert_eq!(strength(15), 50);
        assert!(read(30, true).is_none());
        assert_eq!(case.entries(&case.open()), before);
    }
}

#[test]
fn rechecking_after_a_correction_or_withdrawal_drops_the_answer() {
    for correct in [true, false] {
        let (mut case, engine) = pattern("feeling");
        assert!(answer(&engine, "tea", true).is_some());
        if correct {
            let correction = stretch(9, "I was joking.");
            case.past.0.push(correction.clone());
            block(Edits(case.seat.clone()).correct(
                &owner(),
                &case.past,
                Correction {
                    seq: 1,
                    seen: case.entries(&engine)[0].0,
                    stretch: &correction.source,
                    held: None,
                    now: At(1001),
                },
            ))
            .unwrap();
        } else {
            case.seat.withdraw("line-1");
        }
        assert!(answer(&engine, "tea", true).is_none());
        assert!(answer(&case.open(), "tea", true).is_none());
    }
}

#[test]
fn visits_without_a_reason_cannot_support_a_taste() {
    let mut case = Case::new(4);
    for (i, talk) in case.past.0.iter_mut().enumerate() {
        *talk = stretch(i, "I visited the tea shop.");
    }
    for event in case.policy.experiences.values_mut() {
        event.reason = 0..0;
    }
    let engine = case.open();
    case.draw(&engine);
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    assert!(answer(&engine, "tea", true).is_none());
}

#[test]
fn an_oversized_escaped_entry_is_omitted_whole() {
    let case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        case.deduce(&engine, "trait");
    }
    case.induce(&engine, &"a\u{1}".repeat(2048));
    assert_eq!(case.entries(&engine).len(), 1);
    assert!(answer(&engine, "tea", false).is_none());
}

#[test]
fn withdrawing_a_reaction_keeps_the_world_event_and_removing_a_witness_hides_the_card() {
    use psyche_outlets::commit::{Proposal, StepKey};
    let mut case = Case::new(2);
    let world = Owner::new("app", "Nia", "world").unwrap();
    block(case.seat.start("world")).unwrap();
    for i in 0..2 {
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
        let proposal = Proposal {
            at: At(1),
            kind: "life_close".into(),
            made_from: vec![],
            body: Json(json!({"kind":"close", "what":"Shared tea at the garden."}).to_string()),
        };
        let Committed::Written(ids) = block(case.seat.commit(lease, vec![proposal])).unwrap()
        else {
            panic!()
        };
        case.policy.witnessed(
            Ref::from(&case.past.0[i].lines[0].source),
            ids[0],
            At(1),
            "Shared tea at the garden.".into(),
        );
    }
    let events = || block(case.seat.read("world", &world, 0, 10)).unwrap();
    let before = events();
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        assert!(
            case.ask(&engine)
                .1
                .input
                .contains("Shared tea at the garden.")
        );
        case.deduce(&engine, "relationship");
    }
    case.induce(&engine, "Enjoys sharing tea.");
    let material = answer(&engine, "tea", true).unwrap();
    assert!(material.sources.contains(&record(before[0].seq)));
    let mut removed = case.policy.clone();
    removed.sessions.clear();
    let hidden = case.open().with_dreamer(removed);
    assert!(answer(&hidden, "tea", true).is_none());
    case.seat.withdraw("line-0");
    assert!(answer(&case.open(), "tea", true).is_none());
    assert_eq!(before, events());
}

#[test]
fn disabled_feelings_do_not_write_private_moods_or_consume_the_opt_in_pass() {
    let mut case = Case::new(2);
    case.policy.feelings = false;
    let engine = case.open();
    case.draw(&engine);
    for _ in 0..2 {
        let (step, run) = case.ask(&engine);
        assert!(!run.shape.schema.0.contains("taste"));
        let invalid = Json(
            json!({"observations":[{"kind":"taste","topic":"tea","text":"Floral."}]}).to_string(),
        );
        assert!(
            engine
                .read(
                    &step,
                    &[Asked {
                        run: &run,
                        answer: &invalid
                    }]
                )
                .is_err()
        );
        case.settle(&engine, "moirai_deduce", json!({"observations":[]}));
    }
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
    case.policy.feelings = true;
    let enabled = case.open();
    for _ in 0..2 {
        case.deduce(&enabled, "taste");
    }
    case.induce(&enabled, "Enjoys tea.");
    assert!(answer(&enabled, "tea", true).is_some());
    assert!(answer(&engine, "tea", true).is_none());
}
