// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::engine::{peer::AnswerCards, record};
use psyche_outlets::commit::RecordReader;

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
    assert_eq!(material.impressions().count(), 2);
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
    let mut case = Case::new(2);
    world(&mut case);
    let world = Owner::new("app", "Nia", "world").unwrap();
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

#[test]
fn enabling_feelings_after_traits_reuses_the_experiences_once_per_facet() {
    let mut case = Case::new(2);
    case.policy.feelings = false;
    let disabled = case.open();
    case.draw(&disabled);
    for _ in 0..2 {
        case.deduce(&disabled, "trait");
    }
    case.induce(&disabled, "Notices aromas.");
    let traits = case.entries(&disabled);
    assert_eq!(traits.len(), 1);
    assert!(block(disabled.next(&owner(), NOW)).unwrap().is_none());

    case.policy.feelings = true;
    let enabled = case.open();
    for _ in 0..2 {
        let (step, run) = case.ask(&enabled);
        let schema: serde_json::Value = serde_json::from_str(&run.shape.schema.0).unwrap();
        assert_eq!(
            schema["properties"]["observations"]["items"]["properties"]["kind"]["enum"],
            json!(["taste", "feeling", "relationship"])
        );
        let duplicate = Json(
            json!({"observations":[
                {"kind":"trait","topic":"tea","text":"Notices aromas."}
            ]})
            .to_string(),
        );
        assert!(
            enabled
                .read(
                    &step,
                    &[Asked {
                        run: &run,
                        answer: &duplicate
                    }]
                )
                .is_err()
        );
        case.deduce(&enabled, "taste");
    }
    case.induce(&enabled, "Enjoys tea.");
    let entries = case.entries(&case.open());
    assert_eq!(entries.len(), 2);
    assert!(entries.contains(&traits[0]));
    assert!(entries.iter().any(|(_, entry)| entry.kind == Facet::Taste));
    assert!(entries.iter().all(|(_, entry)| entry.evidence.len() == 2));
    for (feelings, expected) in [(false, traits), (true, entries)] {
        case.policy.feelings = feelings;
        let replay = case.open();
        assert!(block(replay.next(&owner(), NOW)).unwrap().is_none());
        assert_eq!(case.entries(&replay), expected);
    }
}

fn induced(case: &Case, engine: &Engine, kind: &str, n: usize) {
    for _ in 0..n {
        case.deduce(engine, kind);
    }
    case.induce(engine, "Hurt by tea quarrel.");
}

fn strength(engine: &Engine, at: Moment) -> Option<u64> {
    let cards = block(engine.answer_cards(&owner(), "tea", at, true)).unwrap()?;
    let input = cards.input;
    input["person"]["entries"][0]["strength"].as_u64()
}

#[test]
fn a_withdrawal_does_not_revive_a_faded_feeling() {
    let mut case = Case::new(3);
    let engine = case.open();
    case.draw(&engine);
    induced(&case, &engine, "feeling", 3);
    let later = Moment(AT.0 + 40 * DAY);
    assert_eq!(strength(&engine, AT), Some(100));
    assert_eq!(strength(&engine, later), None);
    case.seat.withdraw("line-2");
    case.policy.now = At(later.0 as u64);
    let engine = case.open();
    case.induce(&engine, "Hurt by tea quarrel.");
    let after = strength(&engine, later);
    assert_eq!(after, None);
}

#[test]
fn an_old_event_learned_late_has_already_eased() {
    let mut case = Case::new(2);
    let later = Moment(AT.0 + 400 * DAY);
    case.policy.now = At(later.0 as u64);
    let engine = case.open();
    case.draw(&engine);
    induced(&case, &engine, "feeling", 2);
    let s = strength(&engine, later);
    assert_eq!(s, None);
}

#[test]
fn many_allowed_sessions_still_leave_room_for_a_card() {
    let mut case = Case::new(2);
    let engine = case.open();
    case.draw(&engine);
    induced(&case, &engine, "trait", 2);
    for i in 0..300 {
        case.policy
            .sessions
            .insert(format!("0197f0aa-0000-7000-8000-{i:012}"), true);
    }
    let selected = answer(&case.open(), "tea", false).unwrap();
    assert_eq!(selected.input["sessions"], json!(["chat-0", "chat-1"]));
}

fn world(case: &mut Case) -> Vec<u64> {
    use psyche_outlets::commit::{Proposal, StepKey};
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
                ids[0],
                At(1),
                what.into(),
            );
            ids[0]
        })
        .collect()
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
        case.seat.withdraw(&format!("record:{id}"));
    }
    let answer = Json(
        json!({"observations": [
            {"kind":"feeling","topic":"tea","text":"Enjoyed the garden."}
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
        case.seat.withdraw(&format!("record:{id}"));
    }
    assert!(answer(&case.open(), "tea", true).is_none());
    let left: Vec<_> = snapshot(&case.seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.body.0.contains("the garden"))
        .map(|r| (r.seq, r.proposal.kind, r.proposal.made_from))
        .collect();
    assert!(left.is_empty());
}
