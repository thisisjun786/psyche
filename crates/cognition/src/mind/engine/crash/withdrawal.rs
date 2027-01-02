// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{
    Cancel, Json,
    commit::{Proposal, Refusal, Step},
    outlets::{Cx, Heard, HeardIn, Plug},
    run::Private,
};
use serde_json::json;

mod copies;
mod redraw;

fn setup() -> (Scratch, Arc<Seat>, Engine) {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let worker = fixture::engine(seat.clone());
    (dir, seat, worker)
}

fn ask(worker: &Engine) -> (Step, Private) {
    let Some(Todo::Ask(step, runs)) = block(worker.next(&owner(), NOW)).unwrap() else {
        panic!("expected question")
    };
    (step, *runs.first)
}

fn read(worker: &Engine, step: &Step, run: &Private, answer: &Json) -> Vec<Proposal> {
    worker.read(step, &[Asked { run, answer }]).unwrap()
}

fn write(seat: &Seat, step: Step, proposals: Vec<Proposal>) {
    let Claimed::Yours(c) = block(seat.claim(step, NOW, HOLD, 3)).unwrap() else {
        panic!("missing lease")
    };
    assert!(matches!(
        block(seat.commit(c, proposals)).unwrap(),
        Committed::Written(_)
    ));
}

fn advance(seat: &Seat, worker: &Engine) {
    let (step, run) = ask(worker);
    write(
        seat,
        step.clone(),
        read(worker, &step, &run, &fixture::answer(&run)),
    );
}

fn save_claim(seat: &Seat, worker: &Engine, key: &str, claim: &crate::mind::claim::Claim) -> u64 {
    let step = block(worker.ledger(&owner())).unwrap().step(
        &owner(),
        format!("think/1/{key}/1"),
        claim.rests_on(),
    );
    write(seat, step, vec![super::super::ledger::claim_record(claim)]);
    snapshot(seat).rows.last().unwrap().seq
}

#[test]
fn a_short_fact_from_a_withdrawn_message_is_left_out_whatever_is_set_first() {
    use crate::moirai::Remember;
    use psys_outlets::{
        outlets::{Opening, OpeningIn, SourceRef},
        past::{By, Line, What},
    };

    let (_dir, seat, worker) = setup();
    let facts = Remember::new(seat.clone());
    for (id, text) in [("rule", "Answer in one line."), ("home", "I live in Oslo.")] {
        let line = Line {
            source: SourceRef {
                id: id.into(),
                revision: 1,
            },
            of: None,
            at: At(5),
            utc_offset_min: None,
            what: What::Said {
                by: By::Person,
                text: text.into(),
            },
        };
        block(facts.keep(&owner(), &line, text, NOW)).unwrap();
    }
    let opening = |worker: Engine| {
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
        let notes = block(Plug::<Opening>::at(&worker, &input, &cx)).unwrap();
        notes.into_iter().map(|note| note.text).collect::<String>()
    };
    let withdrew = |line: &SourceRef| line.id == "rule";
    let plain = opening(worker.clone().with_short_facts());
    assert!(
        plain.contains("one line") && plain.contains("Oslo"),
        "{plain}"
    );
    for worker in [
        worker.clone().with_short_facts().with_withdrawn(withdrew),
        worker.with_withdrawn(withdrew).with_short_facts(),
    ] {
        let note = opening(worker);
        assert!(
            !note.contains("one line") && note.contains("Oslo"),
            "{note}"
        );
    }
}

#[test]
fn corrected_short_fact_retires_paraphrases_and_their_dependents_before_selection() {
    use crate::{
        mind::claim::{Claim, Kind, Ref},
        moirai::{FactPlace, Remember},
    };
    use psys_outlets::{
        outlets::{Opening, OpeningIn, SourceRef},
        past::{By, Line, What},
    };

    let (_dir, seat, worker) = setup();
    let worker = worker.with_short_facts();
    advance(&seat, &worker);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    // An opening shows impressions of the person without a question.
    claim.kind = Kind::Reading;
    claim.holder = owner().agent().into();
    claim.about = vec![owner().person().into()];
    claim.text = "Use Oslo for local weather".into();
    let location = save_claim(&seat, &worker, "weather", &claim);
    let mut derived = claim.clone();
    derived.text = "Report Nordic forecasts".into();
    derived.evidence.clear();
    derived.derived_from = vec![Ref::from(&super::super::record(location))];
    save_claim(&seat, &worker, "forecast", &derived);
    // Adjacent evidence on the same line remains valid.
    claim.evidence[0].end = 10;
    claim.text = "Keep the home setting".into();
    save_claim(&seat, &worker, "home", &claim);

    let person = |id: &str, text: &str| Line {
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        of: None,
        at: At(5),
        utc_offset_min: None,
        what: What::Said {
            by: By::Person,
            text: text.into(),
        },
    };
    let facts = Remember::new(seat.clone());
    let home = person("home", "I live in Oslo.");
    block(facts.keep(&owner(), &home, "Oslo", NOW)).unwrap();
    let old = snapshot(&seat).rows.pop().unwrap();
    let body: serde_json::Value = serde_json::from_str(&old.proposal.body.0).unwrap();
    let place = FactPlace::from_fact(old.seq, &body["facts"][0]).unwrap();
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let opening = |session: &str| {
        let input = OpeningIn {
            owner: owner(),
            session: session.into(),
        };
        block(Plug::<Opening>::at(&worker, &input, &cx))
            .unwrap()
            .into_iter()
            .map(|note| note.text)
            .collect::<String>()
    };
    let before = opening("before");
    assert!(
        before.contains("Use Oslo for local weather") && before.contains("Nordic forecasts"),
        "{before}"
    );
    block(facts.replace(
        &owner(),
        place,
        &person("move", "I moved to Rome."),
        "Rome",
        NOW,
    ))
    .unwrap();
    let after = opening("after");
    assert!(
        after.contains("Rome") && after.contains("Keep the home setting"),
        "{after}"
    );
    assert!(
        !after.contains("Oslo") && !after.contains("Nordic forecasts"),
        "{after}"
    );
    let input = HeardIn {
        owner: owner(),
        session: "after".into(),
        words: "Oslo weather, Nordic forecasts and cats".into(),
    };
    let heard = block(Plug::<Heard>::at(&worker, &input, &cx))
        .unwrap()
        .into_iter()
        .map(|note| note.text)
        .collect::<String>();
    assert!(heard.contains("cats"), "{heard}");
    assert!(
        !heard.contains("Oslo") && !heard.contains("Nordic forecasts"),
        "{heard}"
    );
}

#[test]
fn a_correction_of_one_fact_leaves_the_others_of_its_sentence() {
    use crate::{
        mind::{claim::Claim, recall::MemoryView},
        moirai::{FactPlace, Remember},
    };
    use psys_outlets::{
        outlets::SourceRef,
        past::{By, Line, Stretch, What},
    };

    let person = |id: &str, text: &str| Line {
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        of: None,
        at: At(5),
        utc_offset_min: None,
        what: What::Said {
            by: By::Person,
            text: text.into(),
        },
    };
    let text = "나는 서울에 살고 고양이를 두 마리 키워.";
    let line = person("both", text);
    // The saved fact holds the corrected word, or the whole sentence.
    for (quote, new) in [
        ("서울에 살고", "부산으로 이사했어"),
        (text, "이제 부산에 살고 있어"),
    ] {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let past = fixture::Talk(Stretch {
            source: SourceRef {
                id: "talk".into(),
                revision: 1,
            },
            session: "session".into(),
            lines: vec![line.clone()],
        });
        let worker = Engine::new(
            seat.clone(),
            Arc::new(past),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        )
        .with_short_facts();
        let (step, run) = ask(&worker);
        let claim = |text: &str| json!({"line":1,"text":text,"holder":"p","kind":"fact"});
        let mut claims = [
            claim("사용자는 서울에 거주한다."),
            claim("사용자는 고양이 2마리를 키운다."),
        ];
        let input: serde_json::Value = serde_json::from_str(&run.input).unwrap();
        for claim in &mut claims {
            claim["holder"] = input["new"][0]["speaker"].clone();
        }
        let answer = Json(json!({"claims":claims}).to_string());
        write(&seat, step.clone(), read(&worker, &step, &run, &answer));
        let saved: Vec<Claim> = (snapshot(&seat).rows.iter())
            .filter_map(|row| serde_json::from_str(&row.proposal.body.0).ok())
            .collect();
        assert_eq!(saved.len(), 2);

        let facts = Remember::new(seat.clone());
        block(facts.keep(&owner(), &line, quote, NOW)).unwrap();
        let old = snapshot(&seat).rows.pop().unwrap();
        let body: serde_json::Value = serde_json::from_str(&old.proposal.body.0).unwrap();
        let place = FactPlace::from_fact(old.seq, &body["facts"][0]).unwrap();
        // Another fact of the correcting line, kept later, corrects nothing.
        let dog = "강아지도 한 마리 데려왔어.";
        let moved = person("move", &format!("{new}. {dog}"));
        block(facts.replace(&owner(), place, &moved, new, NOW)).unwrap();
        block(facts.keep(&owner(), &moved, dog, NOW)).unwrap();

        let input = HeardIn {
            owner: owner(),
            session: "later".into(),
            words: "사용자가 거주하는 서울, 키우는 고양이".into(),
        };
        let cx = Cx {
            now: NOW,
            utc_offset_min: None,
            deadline: At(4000),
            cancel: Cancel::default(),
        };
        let heard = block(Plug::<Heard>::at(&worker, &input, &cx)).unwrap();
        let heard: String = heard.into_iter().map(|note| note.text).collect();
        assert!(heard.contains("고양이"), "{quote}: {heard}");
        assert!(!heard.contains("서울"), "{quote}: {heard}");
    }
}

#[test]
fn opening_keeps_a_reading_about_the_confirmed_person_label() {
    use crate::mind::claim::{Claim, Kind};
    use psys_outlets::outlets::{Opening, OpeningIn};
    let (_dir, seat, worker) = setup();
    let worker = worker.with_person_label(owner(), "Mira".into());
    advance(&seat, &worker);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    claim.kind = Kind::Reading;
    claim.holder = owner().agent().into();
    claim.about = vec!["Mira".into()];
    claim.text = "Mira likes cats".into();
    let reading = super::super::ledger::claim_record(&claim);
    let step = block(worker.ledger(&owner())).unwrap().step(
        &owner(),
        "think/1/label/1".into(),
        claim.rests_on(),
    );
    write(&seat, step, vec![reading]);
    let input = OpeningIn {
        owner: owner(),
        session: "label".into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let notes = block(Plug::<Opening>::at(&worker, &input, &cx)).unwrap();
    assert_eq!(notes.len(), 1);
    let data: serde_json::Value = serde_json::from_str(&notes[0].text).unwrap();
    assert_eq!(data["memory_data"][0]["text"], "Mira likes cats");
}

#[test]
fn a_label_learned_later_keeps_earlier_memories_of_the_person() {
    use crate::mind::{claim::Kind, thought::reflections};
    use psys_outlets::outlets::{Opening, OpeningIn};
    let (_dir, seat, worker) = setup();
    let owner = owner();
    advance(&seat, &worker);
    let id = snapshot(&seat).rows[0].seq;
    let holder = |worker: &Engine| {
        block(worker.follow(&owner, &Cancel::default())).unwrap();
        let rows = block(worker.standing_claims(&owner, &[id])).unwrap();
        rows[&id].claim.holder.clone()
    };
    assert_eq!(holder(&worker), owner.person());
    // The index still has the lines under the earlier label.
    let mut worker = worker.with_person_label(owner.clone(), "Mira".into());
    assert_eq!(holder(&worker), "Mira");
    for thought in reflections() {
        worker = worker.with_thought(thought);
    }
    let todo = block(worker.next(&owner, NOW)).expect("the lines still match the journal");
    let (Todo::Ask(step, _) | Todo::Ready(step, _)) = todo.expect("something to reflect on");
    assert!(step.key.0.starts_with("think/1/"), "{step:?}");
    // An impression under either name belongs to the opening.
    let first: crate::mind::claim::Claim =
        serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    for (n, name) in [owner.person(), "Mira"].into_iter().enumerate() {
        let mut claim = first.clone();
        claim.kind = Kind::Reading;
        claim.holder = owner.agent().into();
        claim.about = vec![name.into()];
        claim.text = format!("Impression {n} of {name}");
        let step = block(worker.ledger(&owner)).unwrap().step(
            &owner,
            format!("think/1/label/{n}"),
            claim.rests_on(),
        );
        write(
            &seat,
            step,
            vec![super::super::ledger::claim_record(&claim)],
        );
    }
    let input = OpeningIn {
        owner: owner.clone(),
        session: "label".into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let notes = block(Plug::<Opening>::at(&worker, &input, &cx)).unwrap();
    assert!(notes[0].text.contains("Impression 0") && notes[0].text.contains("Impression 1"));
}

#[test]
fn private_batches_do_not_stall_or_enter_later_thoughts() {
    use crate::mind::{
        claim::{Claim, Kind, Ref, Visibility},
        engine::{
            ledger::{Ledger, claim_record},
            order::Numbers,
            record,
            think::FRESH,
        },
    };
    let (_dir, seat, worker) = setup();
    // Finish the public conversation before adding a full batch of private facts.
    let drain = |worker: &Engine| {
        let mut prompts = Vec::new();
        for _ in 0..16 {
            match block(worker.next(&owner(), NOW)).unwrap() {
                None => return prompts,
                Some(Todo::Ready(step, rows)) => write(&seat, step, rows),
                Some(Todo::Ask(step, runs)) => {
                    let run = &runs.first;
                    prompts.push(run.input.clone());
                    let rows = read(worker, &step, run, &fixture::answer(run));
                    write(&seat, step, rows);
                }
            }
        }
        panic!("worker did not settle");
    };
    drain(&worker);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    claim.about = vec!["topic".into()];
    let append = |label: &str, claim: &Claim, count| {
        let step = block(worker.ledger(&owner())).unwrap().step(
            &owner(),
            format!("think/1/import/{label}"),
            claim.rests_on(),
        );
        write(
            &seat,
            step,
            (0..count).map(|_| claim_record(claim)).collect(),
        );
        snapshot(&seat).rows.last().unwrap().seq
    };
    let mut private = claim.clone();
    private.visibility = Visibility::Private;
    private.holder = "another".into();
    private.text = "private text".into();
    let parent = append("private", &private, FRESH);
    let mut child = claim.clone();
    child.text = "private descendant".into();
    child.derived_from = vec![Ref::from(&record(parent))];
    append("descendant", &child, 1);
    let mut reading = claim.clone();
    reading.kind = Kind::Reading;
    reading.holder = "another".into();
    reading.text = "foreign reading".into();
    append("reading", &reading, 1);
    assert!(drain(&worker).is_empty());

    claim.text = "later public text".into();
    let last = append("public", &claim, 1);
    let prompts = drain(&worker);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains(&claim.text));
    let reopened = fixture::engine(seat.clone());
    assert!(drain(&reopened).is_empty());
    let mut ledger = block(Ledger::load(&*seat, &owner())).unwrap();
    let page =
        block(reopened.page_material(&owner(), &[last], &mut ledger, &Numbers::default())).unwrap();
    assert!(page.near.iter().all(|r| !r.claim.text.contains("private")));
}

#[test]
fn opening_excludes_impressions_with_a_private_ancestor() {
    use crate::mind::claim::{Claim, Kind, Ref, Visibility};
    use psys_outlets::outlets::OpeningIn;

    let (_dir, seat, worker) = setup();
    advance(&seat, &worker);
    let original: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    let mut private = original.clone();
    private.holder = "other".into();
    private.visibility = Visibility::Private;
    private.text = "Private basis".into();
    let parent = save_claim(&seat, &worker, "basis", &private);
    let mut child = original.clone();
    let impression = |claim: &mut Claim, text: &str| {
        claim.kind = Kind::Reading;
        claim.holder = owner().agent().into();
        claim.about = vec![owner().person().into()];
        claim.text = text.into();
    };
    impression(&mut child, "Hidden impression");
    child.evidence.clear();
    child.derived_from = vec![Ref::from(&super::super::record(parent))];
    let restricted = save_claim(&seat, &worker, "derived", &child);
    let mut visible = original;
    impression(&mut visible, "Public impression");
    let shown = save_claim(&seat, &worker, "public", &visible);
    let input = OpeningIn {
        owner: owner(),
        session: "private-parent".into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let notes = block(worker.opening(&input, &cx, 4096)).unwrap();
    assert_eq!(notes.len(), 1);
    let note = &notes[0];
    assert!(note.text.contains("Public impression"), "{}", note.text);
    assert!(!note.text.contains("Hidden impression"), "{}", note.text);
    assert!(note.from.contains(&super::super::record(shown)));
    for n in [parent, restricted] {
        assert!(!note.from.contains(&super::super::record(n)));
    }
}

#[test]
fn opening_counts_whole_unicode_entries_and_only_marks_delivered_ranges() {
    use crate::mind::claim::{Claim, Kind};
    use psys_outlets::outlets::{Opening, OpeningIn};
    let (_dir, seat, worker) = setup();
    advance(&seat, &worker);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    claim.kind = Kind::Reading;
    claim.holder = owner().agent().into();
    claim.about = vec![owner().person().into()];
    claim.text = "도시를 좋아한다".into();
    let first = super::super::ledger::claim_record(&claim);
    claim.text = "오슬로가 편하다".into();
    let second = super::super::ledger::claim_record(&claim);
    let step = block(worker.ledger(&owner())).unwrap().step(
        &owner(),
        "think/1/example/1".into(),
        claim.rests_on(),
    );
    write(&seat, step, vec![first, second]);
    let input = |session: &str| OpeningIn {
        owner: owner(),
        session: session.into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let full = block(Plug::<Opening>::at(&worker, &input("full"), &cx)).unwrap();
    let data: serde_json::Value = serde_json::from_str(&full[0].text).unwrap();
    assert_eq!(data["memory_data"][0]["text"], "도시를 좋아한다");
    assert_eq!(data["memory_data"][1]["text"], "오슬로가 편하다");
    let budget = full[0].text.chars().count();
    assert_eq!(
        block(worker.opening(&input("exact"), &cx, budget)).unwrap(),
        full
    );
    let small = input("small");
    assert!(block(worker.opening(&small, &cx, 0)).unwrap().is_empty());
    let first = block(worker.opening(&small, &cx, budget - 1)).unwrap();
    assert!(first[0].text.chars().count() < budget);
    let one: serde_json::Value = serde_json::from_str(&first[0].text).unwrap();
    assert_eq!(one["memory_data"], json!([data["memory_data"][0]]));
    let next = block(worker.opening(&small, &cx, budget)).unwrap();
    let rest: serde_json::Value = serde_json::from_str(&next[0].text).unwrap();
    assert_eq!(rest["memory_data"], json!([data["memory_data"][1]]));
}

fn heard(worker: &Engine) -> String {
    let input = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: "Oslo cats".into(),
    };
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(2500),
        cancel: Cancel::default(),
    };
    block(Plug::<Heard>::at(worker, &input, &cx))
        .unwrap()
        .into_iter()
        .map(|n| n.text)
        .collect()
}

#[test]
fn just_ended_words_are_available_before_the_first_step() {
    let (_dir, _, worker) = setup();
    let note = heard(&worker);
    assert!(note.contains("Oslo") && note.contains("cats"), "{note}");
}

#[test]
fn local_yesterday_reaches_recall_from_the_hosts_line_and_context() {
    use crate::mind::recall::MemoryView;
    use psys_outlets::{
        outlets::SourceRef,
        past::{By, Line, Stretch, What},
    };
    let source = |id: &str| SourceRef {
        id: id.into(),
        revision: 1,
    };
    let line = |id: &str, at, offset| Line {
        utc_offset_min: offset,
        of: None,
        source: source(id),
        at: At(at),
        what: What::Said {
            by: By::Person,
            text: id.into(),
        },
    };
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    for (offset, order) in [
        (None, ["first", "second"]),
        (Some(540), ["second", "first"]),
    ] {
        let past = fixture::Talk(Stretch {
            source: source("talk"),
            session: "session".into(),
            lines: vec![
                line("first", 1_709_110_000_000, None),
                line("second", 1_709_200_000_000, Some(-210)),
            ],
        });
        let worker = Engine::new(
            seat.clone(),
            Arc::new(past),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        );
        let input = HeardIn {
            owner: owner(),
            session: "new".into(),
            words: "yesterday".into(),
        };
        let cx = Cx {
            utc_offset_min: offset,
            now: At(1_709_236_800_000),
            deadline: At(1_709_236_803_000),
            cancel: Cancel::default(),
        };
        let notes = block(Plug::<Heard>::at(&worker, &input, &cx)).unwrap();
        assert!(order.iter().all(|text| notes[0].text.contains(text)));
        // With room for one line, the better match of the two is the one shown.
        let small = worker.with_recall_limits(170, Default::default());
        small.restore(&input.owner, &input.session, &[]);
        let lead = block(Plug::<Heard>::at(&small, &input, &cx)).unwrap();
        assert!(
            lead[0].text.contains(order[0]),
            "{offset:?} {}",
            lead[0].text
        );
        assert!(
            !lead[0].text.contains(order[1]),
            "{offset:?} {}",
            lead[0].text
        );
        assert!(notes[0].text.contains("-03:30"), "{}", notes[0].text);
    }
}

#[test]
fn withdrawn_before_form_is_neither_a_source_nor_context() {
    let (_dir, seat, worker) = setup();
    seat.withdraw("home").unwrap();
    let (step, run) = ask(&worker);
    assert!(!run.input.contains("Oslo"));
    assert!(run.input.contains("cats"));
    assert!(step.basis.iter().all(|s| s.id != "home"));
}

#[test]
fn a_paraphrase_survives_reopening_and_withdrawal_of_an_unrelated_line() {
    let (_dir, seat, worker) = setup();
    advance(&seat, &worker);
    seat.withdraw("home").unwrap();
    let worker = fixture::engine(seat.clone());
    let (_, run) = ask(&worker);
    assert_eq!(run.label, "moirai_summary");
    assert!(!run.input.contains("Oslo"));
    assert!(run.input.contains("cats"));
    let rows = snapshot(&seat).rows;
    let kept = rows
        .iter()
        .find(|r| r.proposal.kind == kind::CLAIM)
        .unwrap();
    assert_eq!(kept.proposal.made_from.len(), 1);
    assert_eq!(kept.proposal.made_from[0].id, "pets");
    let note = heard(&worker);
    assert!(note.contains("cats") && !note.contains("Oslo"));
}

#[test]
fn withdrawal_during_thought_fences_answer_and_next_wake_rebuilds() {
    let (_dir, seat, worker) = setup();
    advance(&seat, &worker);
    let (step, run) = ask(&worker);
    assert!(run.input.contains("Oslo"));
    let Claimed::Yours(c) = block(seat.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    seat.withdraw("home").unwrap();
    let proposals = read(&worker, &step, &run, &fixture::answer(&run));
    assert_eq!(
        block(seat.commit(c, proposals)).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
    let (_, next) = ask(&worker);
    assert!(next.input.contains("cats") && !next.input.contains("Oslo"));
}

#[test]
fn committed_descendants_fall_and_unrelated_records_survive_reopening() {
    let dir = Scratch::new();
    drive(&dir.0, Cut::None, NOW).unwrap();
    let seat = Arc::new(Seat::open(&dir.0));
    seat.withdraw("home").unwrap();
    let worker = fixture::engine(seat.clone());
    let rows = snapshot(&seat).rows;
    assert_eq!(
        rows.iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .count(),
        2
    );
    assert!(rows.iter().all(|r| !r.proposal.body.0.contains("Oslo")));
    let note = heard(&worker);
    assert!(note.contains("cats") && !note.contains("Oslo"));
}

#[test]
fn bad_items_are_local_and_coverage_contains_no_answer_text() {
    let (_dir, _, worker) = setup();
    let (step, run) = ask(&worker);
    let raw = json!({"claims":[null,{"line":2,"quote":"missing","text":"secret"},
        {"line":1,"text":"I live in Oslo.","holder":"Nia","kind":"fact"},
        {"line":1,"text":"Oslo","holder":"Nia","kind":"fact"}]});
    let proposals = read(&worker, &step, &run, &Json(raw.to_string()));
    assert_eq!(proposals.len(), 3);
    assert_eq!(proposals[0].kind, kind::CLAIM);
    // A second claim falls with the same source.
    assert_eq!(proposals[1].kind, kind::CLAIM);
    assert_eq!(proposals[1].made_from[0].id, "home");
    assert_eq!(proposals[2].kind, kind::LEFT_OUT);
    let body: serde_json::Value = serde_json::from_str(&proposals[2].body.0).unwrap();
    assert_eq!(body["dropped"].as_array().unwrap().len(), 2);
    assert_eq!(body["undrawn"].as_array().unwrap().len(), 2);
    for text in ["secret", "Oslo", "cats", "missing"] {
        assert!(!proposals[2].body.0.contains(text));
    }
}

#[test]
fn withdrawn_names_never_survive_in_omission_diagnostics() {
    use super::super::{ledger::proposals, order::Numbers};
    use crate::mind::{
        claim::{Moment, Ref},
        ports::Item,
        thought::Offer,
    };
    let (_dir, seat, worker) = setup();
    advance(&seat, &worker);
    let (step, _) = ask(&worker);
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    let material = block(worker.material(&owner(), &[1], &Numbers::default())).unwrap();
    let offer = Offer {
        left_out: vec![
            (
                Item::Claim(1),
                r#"distinct names: ["Oslo","オスロ"]"#.into(),
            ),
            (Item::Claim(1), "unrelated against record:99".into()),
            (Item::Claim(1), "reading 4: malformed reading".into()),
            (Item::Claim(1), "Oslo".into()),
            (
                Item::Said(Ref {
                    id: "Oslo".into(),
                    revision: 1,
                }),
                "missing".into(),
            ),
        ],
        ..Offer::default()
    };
    let rows = proposals(&material, offer, Moment(1), &Default::default());
    let body: serde_json::Value = serde_json::from_str(&rows[0].body.0).unwrap();
    assert_eq!(body["items"][0]["id"]["id"], "record:1");
    assert_eq!(body["items"][0]["reason"], "distinct_names");
    assert_eq!(body["items"][1]["reason"], "unrelated");
    assert_eq!(body["items"][2]["reason"], "malformed_reading");
    assert_eq!(body["items"][3]["reason"], "not_offered");
    assert_eq!(body["items"][4], json!({"reason":"invalid_support"}));
    let mut step = step;
    step.key = StepKey("think/1/concept/example".into());
    write(&seat, step, rows);
    seat.withdraw("home").unwrap();
    let remaining = snapshot(&seat).rows;
    assert!(
        remaining
            .iter()
            .any(|r| r.proposal.body.0.contains("distinct_names"))
    );
    for row in remaining {
        assert!(!row.proposal.body.0.contains("Oslo"));
        assert!(!row.proposal.body.0.contains("オスロ"));
    }
}

#[test]
fn stale_or_unreadable_answers_cannot_become_claims() {
    let (_dir, seat, worker) = setup();
    let (step, mut run) = ask(&worker);
    let good = fixture::answer(&run);
    for raw in ["", "{", "null", "[]", "{\"claims\":false}"] {
        assert!(
            worker
                .read(
                    &step,
                    &[Asked {
                        run: &run,
                        answer: &Json(raw.into())
                    }]
                )
                .is_err()
        );
    }
    run.limits.ms -= 1;
    assert_eq!(read(&worker, &step, &run, &good).len(), 3);
    run.input.clear();
    assert!(
        worker
            .read(
                &step,
                &[Asked {
                    run: &run,
                    answer: &good
                }]
            )
            .is_err()
    );
    seat.unavailable
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(block(worker.next(&owner(), NOW)).is_err());
}

#[test]
fn a_reply_to_any_other_request_is_refused_before_it_is_read() {
    let (_dir, _seat, worker) = setup();
    let (step, run) = ask(&worker);
    assert_eq!(run.label, "form_draw");
    let good = fixture::answer(&run);
    let changes: [fn(&mut Private); 8] = [
        |r| r.owner = Owner::new("app", "Ben", "agent").unwrap(),
        |r| r.model.push('x'),
        |r| r.effort = "high".into(),
        |r| r.instructions.push('x'),
        |r| r.input = r.input.replace("Oslo", "Rome"),
        |r| r.shape.schema = Json("{}".into()),
        |r| r.limits.turns += 1,
        |r| r.limits.ms += 1,
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let mut other = run.clone();
        change(&mut other);
        assert_ne!(other, run, "change {n}");
        let asked = [Asked {
            run: &other,
            answer: &good,
        }];
        let refused = worker.read(&step, &asked).unwrap_err();
        assert_eq!(refused.0, "request changed", "change {n}");
    }
    assert_eq!(read(&worker, &step, &run, &good).len(), 3);
}

mod revisions;
