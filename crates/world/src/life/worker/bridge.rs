// SPDX-License-Identifier: AGPL-3.0-only
//! What a character brings along from outside: who sees it, what of it can be written down
//! and which model is asked.
use super::Living;
use crate::{
    Memories, Memory,
    life::{book::tests::Pages, ledger::*, support::*},
};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::Step,
    outlets::SourceRef,
    run::{Asked, CallKind, CallProfile, Private, Runs, Todo, Worker, WorkerError},
    seat_test::block,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The second is too short to be found inside a longer text, so it has to count on its own.
const TOLD: [&str; 3] = [
    "The visitor is learning to swim before the summer",
    "Fears geese.",
    "The visitor misses the smell of their grandmother's kitchen.",
];

fn told(n: usize) -> SourceRef {
    SourceRef {
        id: format!("told/{n}"),
        revision: 1,
    }
}

/// Only Kite knows the person.
struct Close;

impl Memories for Close {
    fn recall<'a>(
        &'a self,
        who: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async {
            let lines = (0..).map(told).zip(TOLD.map(String::from));
            Ok((who.agent() == "kite")
                .then(|| Memory::gather(lines))
                .flatten())
        })
    }
}

fn meeting(why: Meaning) -> Pages {
    let noon = at(0, 12, 0);
    let tick = Body::Tick(Tick {
        at: noon,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![Encounter {
            place: "cafe".into(),
            agents: ["kite".into(), "reed".into()],
            why,
            sought_by: None,
            joined: vec![],
        }],
    });
    Pages {
        rows: vec![record(1, "tick", noon, &tick)],
        done: vec![1],
        ..Pages::default()
    }
}

fn strong() -> CallProfile {
    CallProfile {
        max_output: Some(9000),
        ..CallProfile::new("strong", "high")
    }
}

fn open(seat: &Pages) -> Living {
    Living::new(setting(), Arc::new(seat.clone())).unwrap()
}

fn all(runs: &Runs) -> Vec<&Private> {
    runs.iter().collect()
}

/// The next question, with every step that needs no model done.
fn question(seat: &mut Pages, now: Ms, with: impl Fn(Living) -> Living) -> (Living, Step, Runs) {
    loop {
        let living = with(open(seat));
        match block(living.next(&setting().owner, At(now))).unwrap() {
            Some(Todo::Ready(step, proposals)) => seat.append(step, proposals),
            Some(Todo::Ask(step, runs)) => return (living, step, runs),
            None => panic!("nothing is due"),
        }
    }
}

fn read(
    living: &Living,
    step: &Step,
    runs: &Runs,
    answers: &[Value],
) -> Result<Vec<psys_outlets::commit::Proposal>, WorkerError> {
    let answers: Vec<_> = answers.iter().map(|a| Json(a.to_string())).collect();
    let asked: Vec<_> = runs
        .iter()
        .zip(&answers)
        .map(|(run, answer)| Asked { run, answer })
        .collect();
    living.read(step, &asked)
}

/// Refused for what it copies and not for its form.
fn copied<T: std::fmt::Debug>(answer: Result<T, WorkerError>, line: &str) {
    assert_eq!(answer.unwrap_err().0, crate::draw::memory::REASON, "{line}");
}

fn say(text: &str) -> Value {
    json!({"say":text,"does":null,"offer":null,"answer":null,"mentions":[],"leaves":false})
}

fn turns(text: &str) -> Vec<Value> {
    let mut does = say("Hello.");
    does["does"] = json!(text);
    let mut aim = say("Hello.");
    aim["offer"] = json!({"plan":null,"aim":text,"next":null,"over":false});
    let mut next = say("Hello.");
    next["offer"] = json!({"plan":null,"aim":"Go out on the water.","over":false,
        "next":{"place":"pier","what":text,"days":1,"at":"12:00"}});
    vec![say(text), does, aim, next]
}

#[test]
fn a_day_is_asked_of_the_light_model_and_a_held_meeting_of_the_strong_one() {
    let light = |run: &Private| {
        assert_eq!(run.call, Some(CallKind::World), "{}", run.label);
        assert_eq!(CallProfile::of(run), setting().profile);
    };
    let morning =
        |with: &dyn Fn(Living) -> Living| question(&mut Pages::default(), at(0, 5, 0), with).2;
    let split = |living: Living| living.with_meetings(strong());
    all(&morning(&split)).into_iter().for_each(light);

    // An exchange in passing is as light as the day it belongs to.
    let (_, step, runs) = question(&mut meeting(Meaning::Everyday), at(0, 12, 0), split);
    assert!(step.key.0.starts_with("chat/") || runs.first.label == "world_chat");
    all(&runs).into_iter().for_each(light);

    let mut seat = meeting(Meaning::Unsettled);
    let mut asked = vec![];
    loop {
        // The product that chose no second model is asked just what it was before.
        let (_, _, plain) = question(&mut seat, at(0, 12, 0), |living| living);
        all(&plain).into_iter().for_each(light);
        let (living, step, runs) = question(&mut seat, at(0, 12, 0), split);
        for (run, plain) in runs.iter().zip(plain.iter()) {
            assert_eq!(run.call, Some(CallKind::WorldMeeting));
            assert_eq!(CallProfile::of(run), strong());
            assert!(run.limits.ms > plain.limits.ms, "more thought, more time");
            assert_eq!(
                (&run.instructions, &run.input, &run.lane),
                (&plain.instructions, &plain.input, &plain.lane)
            );
            asked.push(run.label.clone());
        }
        if runs.first.label == "world_witness" {
            break;
        }
        let mut words = say("Goodbye.");
        words["leaves"] = json!(true);
        let proposals = read(&living, &step, &runs, &[words]).unwrap();
        seat.append(step, proposals);
    }
    assert_eq!(
        asked,
        [
            "world_turn",
            "world_turn",
            "world_witness",
            "world_side",
            "world_side"
        ]
    );
}

#[test]
fn what_the_person_told_reaches_its_holder_alone_and_never_the_record() {
    let with = |living: Living| living.with_memories(Arc::new(Close));
    let holds = |text: &str| TOLD.iter().any(|line| text.contains(line));
    let shown = |step: &Step, runs: &Runs| {
        let mut knows = false;
        for run in runs.iter() {
            let kite = run.lane.0.ends_with("/kite");
            let input: Value = serde_json::from_str(&run.input).unwrap();
            assert_eq!(holds(&run.input), kite, "{}", run.lane.0);
            assert_eq!(
                run.instructions.contains("from someone who is not here"),
                kite
            );
            if kite {
                assert_eq!(input["remembered"], json!([TOLD.join("\n")]));
                knows = true;
            }
        }
        for n in 0..TOLD.len() {
            assert_eq!(step.basis.contains(&told(n)), knows, "{}", step.key.0);
        }
        knows
    };

    // Kite's morning. Whoever is around can read what they set out to do.
    let mut s = setting();
    s.cast.retain(|c| c.id == "kite");
    s.ties.clear();
    s.seeds.clear();
    let living = with(Living::new(s, Arc::new(Pages::default())).unwrap());
    let morning = at(0, 8, 0);
    let Some(Todo::Ask(step, runs)) = block(living.next(&setting().owner, At(morning))).unwrap()
    else {
        panic!("expected a morning");
    };
    assert!(shown(&step, &runs));
    let day = |what: &str, purpose: &str| {
        json!({"tries":[{"at":"09:00","until":"10:00","place":"pier","what":what,"with":[]}],
            "plans":[{"move":"new","purpose":purpose,"next":null}],"comments":[]})
    };
    for line in TOLD {
        for answer in [day(line, "Draw it."), day("Swim a little.", line)] {
            copied(read(&living, &step, &runs, &[answer]), line);
        }
    }
    // It can still move them.
    let moved = day("Swim out to the buoy.", "Get used to cold water.");
    let [moved] = <[_; 1]>::try_from(read(&living, &step, &runs, &[moved]).unwrap()).unwrap();
    assert!(moved.body.0.contains("Swim out to the buoy."));

    let mut seat = meeting(Meaning::Unsettled);
    let mut fronts = vec![];
    for n in 0.. {
        let (living, step, runs) = question(&mut seat, at(0, 12, 0), with);
        let knows = shown(&step, &runs);
        if runs.first.label == "world_witness" {
            assert!(knows);
            let what = |text: &str| json!({"what":text});
            let side = |told: &str, spoke: &str| json!({"spoke":spoke,"told":[told],"heard":[],"matters":{}});
            let fine = [
                what("Reed and Kite greeted each other."),
                side("I said hello.", "Plain."),
                side("I said hello.", "Plain."),
            ];
            for line in TOLD {
                let finished = format!("{}.", line.trim_end_matches('.'));
                for (i, leak) in [
                    (0, what(&finished)),
                    (1, side(line, "Plain.")),
                    (1, side("I said hello.", line)),
                    (2, side(line, "Plain.")),
                ] {
                    let mut answers = fine.clone();
                    answers[i] = leak;
                    copied(read(&living, &step, &runs, &answers), line);
                }
            }
            let proposals = read(&living, &step, &runs, &fine).unwrap();
            seat.append(step, proposals);
            break;
        }
        if knows {
            for line in TOLD {
                for answer in turns(line) {
                    copied(read(&living, &step, &runs, &[answer]), line);
                }
            }
            // Memories stand in the part of the request that every turn repeats.
            let (front, _) = runs.first.input.split_once(r#""scene""#).unwrap();
            fronts.push((runs.first.instructions.clone(), front.to_owned()));
        }
        let mut words = say("The water looks calm.");
        words["leaves"] = json!(n >= 4);
        let proposals = read(&living, &step, &runs, &[words]).unwrap();
        seat.append(step, proposals);
    }
    assert!(fronts.len() > 1 && fronts.windows(2).all(|two| two[0] == two[1]));
    assert!(fronts[0].1.contains(TOLD[0]));
    assert!(seat.rows.iter().all(|row| !holds(&row.proposal.body.0)));
}

#[test]
fn one_withdrawn_statement_takes_the_whole_memory_out_of_the_step() {
    for n in 0..TOLD.len() {
        let mut seat = Pages {
            withdrawn: Some(told(n)),
            ..Pages::default()
        };
        let mut s = setting();
        s.cast.retain(|c| c.id == "kite");
        s.ties.clear();
        s.seeds.clear();
        seat.rows.clear();
        let next = |seat: &Pages, memories: bool| {
            let mut living = Living::new(s.clone(), Arc::new(seat.clone())).unwrap();
            if memories {
                living = living.with_memories(Arc::new(Close));
            }
            match block(living.next(&s.owner, At(at(0, 8, 0)))).unwrap() {
                Some(Todo::Ask(step, runs)) => (step, runs.first.instructions, runs.first.input),
                _ => panic!("expected a morning"),
            }
        };
        assert_eq!(next(&seat, true), next(&seat, false));
        seat.withdrawn = None;
        assert_ne!(next(&seat, true), next(&seat, false));
    }
}

#[test]
fn a_character_with_a_model_of_their_own_is_asked_by_it_alone() {
    let own = || CallProfile::new("own", "medium");
    let with = |living: Living| {
        let living = living.with_meetings(strong());
        living
            .with_profiles([("kite".into(), own())].into())
            .unwrap()
    };
    let mut seat = meeting(Meaning::Unsettled);
    let (mut kites, mut others) = (0, 0);
    loop {
        let (living, step, runs) = question(&mut seat, at(0, 12, 0), with);
        for run in runs.iter() {
            assert_eq!(run.call, Some(CallKind::WorldMeeting));
            let kite = run.lane.0.ends_with("/kite");
            let model = if kite { own() } else { strong() };
            assert_eq!(CallProfile::of(run), model, "{}", run.lane.0);
            *(if kite { &mut kites } else { &mut others }) += 1;
        }
        if runs.first.label == "world_witness" {
            break;
        }
        let mut words = say("Goodbye.");
        words["leaves"] = json!(true);
        let proposals = read(&living, &step, &runs, &[words]).unwrap();
        seat.append(step, proposals);
    }
    // One turn and one side each, and the witness of both.
    assert_eq!((kites, others), (2, 3));
    let stranger = open(&seat).with_profiles([("nobody".into(), own())].into());
    assert!(stranger.is_err());
}
