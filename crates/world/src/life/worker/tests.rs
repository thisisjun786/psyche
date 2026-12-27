// SPDX-License-Identifier: MIT
use super::{Living, News, check};
use crate::{
    Memories, Memory,
    draw::memory,
    life::{
        body,
        book::tests::{Pages, history},
        ledger::*,
        support::*,
    },
};
use contracts::{
    At, BoxFuture, Json, Owner,
    commit::{Record, Step},
    outlets::SourceRef,
    run::{Asked, Todo, Worker, WorkerError},
    seat_test::block,
};
use serde_json::json;
use std::sync::Arc;

struct Recalled(&'static str);

impl Memories for Recalled {
    fn recall<'a>(
        &'a self,
        _: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async {
            Ok(Some(Memory {
                source: SourceRef {
                    id: "note".into(),
                    revision: 1,
                },
                detail: self.0.into(),
            }))
        })
    }
}

#[test]
fn a_meeting_without_a_word_ends_without_a_model_however_often_it_restarts() {
    // The second one stands in the id of the meeting, which no model wrote.
    for recalled in ["Brass compass.", "Kite Reed"] {
        a_silent_meeting_ends(recalled);
    }
}

fn a_silent_meeting_ends(recalled: &'static str) {
    let setting = setting();
    let noon = at(0, 12, 0);
    let encounter = Encounter {
        place: "cafe".into(),
        agents: ["kite".into(), "reed".into()],
        why: Meaning::Unsettled,
        sought_by: None,
    };
    let tick = Body::Tick(Tick {
        at: noon,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![encounter],
    });
    let mut seat = Pages {
        rows: vec![record(1, "tick", noon, &tick)],
        done: vec![1],
        ..Pages::default()
    };
    let mut asked = Vec::new();
    loop {
        let living = Living::new(setting.clone(), Arc::new(seat.clone()))
            .unwrap()
            .with_memories(Arc::new(Recalled(recalled)));
        let todo = block(living.next(&setting.owner, At(noon)))
            .unwrap()
            .unwrap();
        let (step, proposals, model) = match todo {
            Todo::Ready(step, proposals) => (step, proposals, false),
            Todo::Ask(step, _) => {
                let nothing = living.give_up(&step);
                (step, nothing, true)
            }
        };
        let seq = seat.done.len() as Seq + 1;
        assert_eq!(step.seen, Some(seq - 1));
        let [proposal] = <[_; 1]>::try_from(proposals).unwrap();
        let written = Record {
            seq,
            engine: step.engine,
            owner: step.owner,
            key: step.key,
            proposal,
        };
        let done = body(&written).unwrap().unwrap();
        seat.rows.push(written);
        seat.done.push(seq);
        asked.push(model);
        if let Body::Close(close) = done {
            assert_eq!(close.ending, Ending::Silent);
            assert!(close.what.is_none() && close.sides.is_empty());
            break;
        }
    }
    assert_eq!(asked, [false, true, true, false]);
    let living = Living::new(setting, Arc::new(seat)).unwrap();
    assert!(block(living.life()).unwrap().meeting.is_none());
}

#[test]
fn life_is_read_on_from_where_it_was_until_something_is_withdrawn() {
    let fresh = |seat: &Pages| {
        let living = Living::new(setting(), Arc::new(seat.clone())).unwrap();
        block(living.life()).unwrap()
    };
    let mut seat = history();
    let mut living = Living::new(setting(), Arc::new(seat.clone())).unwrap();
    let before = block(living.life()).unwrap();

    let gap = Body::Gap(Gap { from: 6, to: 9 });
    seat.rows.push(record(9, "9", 9, &gap));
    seat.done.push(9);
    let expected = fresh(&seat);
    assert_ne!(expected, before);
    // Reading from the first record again fails here.
    seat.fail_after = Some(0);
    living.seat = Arc::new(seat.clone());
    assert_eq!(block(living.life()).unwrap(), expected);

    seat.fail_after = None;
    seat.withdrawn = Some(SourceRef {
        id: "letter".into(),
        revision: 3,
    });
    seat.rows.remove(1);
    living.seat = Arc::new(seat.clone());
    let left = block(living.life()).unwrap();
    assert_eq!(left, fresh(&seat));
    assert!(!format!("{left:?}").contains("The ferry is late."));
    assert!(format!("{expected:?}").contains("The ferry is late."));
}

/// Takes up to `steps` further steps in which no model answers.
fn go_on(seat: &mut Pages, setting: &Setting, now: &mut At, steps: usize) {
    let mail = Outside::Words {
        source: SourceRef {
            id: "mail".into(),
            revision: 1,
        },
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: "The ferry is late.".into(),
        at: at(0, 11, 0),
    };
    for _ in 0..steps {
        let living = Living::new(setting.clone(), Arc::new(seat.clone()))
            .unwrap()
            .with_news(Arc::new(Post(mail.clone())));
        let (step, proposals) = loop {
            match block(living.next(&setting.owner, *now)).unwrap() {
                Some(Todo::Ready(step, proposals)) => break (step, proposals),
                Some(Todo::Ask(step, _)) => {
                    assert!(!step.key.0.contains("/after/"), "asked to write it again");
                    let nothing = living.give_up(&step);
                    break (step, nothing);
                }
                None => {
                    *now = block(living.wake_at(&setting.owner, *now))
                        .unwrap()
                        .unwrap()
                }
            }
        };
        assert!(
            seat.keys.values().all(|key| *key != step.key),
            "{} was finished before",
            step.key.0
        );
        let seq = seat.done.len() as Seq + 1;
        let [proposal] = <[_; 1]>::try_from(proposals).unwrap();
        seat.keys.insert(seq, step.key.clone());
        seat.done.push(seq);
        seat.rows.push(Record {
            seq,
            engine: step.engine,
            owner: step.owner,
            key: step.key,
            proposal,
        });
    }
}

#[test]
fn life_goes_on_whichever_record_is_withdrawn() {
    let setting = setting();
    let noon = at(0, 12, 0);
    let mut seat = Pages::default();
    let mut now = At(setting.begin);
    go_on(&mut seat, &setting, &mut now, 6);
    // Two of them pass each other and then meet, which nobody plans when no model answers.
    let met = |why| Encounter {
        place: "cafe".into(),
        agents: ["kite".into(), "reed".into()],
        why,
        sought_by: None,
    };
    let seq = seat.done.len() as Seq + 1;
    let tick = Body::Tick(Tick {
        at: noon.max(now.0),
        verdicts: vec![],
        sights: vec![],
        encounters: vec![met(Meaning::Everyday), met(Meaning::Unsettled)],
    });
    now = At(noon.max(now.0));
    seat.rows.push(record(seq, "tick/met", now.0, &tick));
    seat.done.push(seq);
    seat.keys
        .insert(seq, contracts::commit::StepKey("tick/met".into()));
    go_on(&mut seat, &setting, &mut now, 9);
    let kinds: std::collections::BTreeSet<_> =
        seat.rows.iter().map(|r| r.proposal.kind.clone()).collect();
    assert!(kinds.len() >= 7, "{kinds:?}");
    for seq in 1..=seat.done.len() as Seq {
        let mut left = seat.clone();
        let gone = SourceRef {
            id: format!("record:{seq}"),
            revision: 1,
        };
        // The seat takes along what was made from it.
        left.rows
            .retain(|r| r.seq != seq && !r.proposal.made_from.contains(&gone));
        left.withdrawn = Some(gone.clone());
        let mail = seat.keys[&seq].0.starts_with("in/");
        assert_eq!(
            left.rows.len() + 1,
            seat.rows.len(),
            "whatever is taken back leaves the rest of the days as they were"
        );
        go_on(&mut left, &setting, &mut now.clone(), 20);
        let stuck = left.keys.values().find(|key| key.0.ends_with("/after/2"));
        assert_eq!(stuck, None, "passed over once and still due");
        let text = left
            .rows
            .iter()
            .any(|r| r.proposal.body.0.contains("The ferry is late."));
        assert_eq!(text, !mail, "withdrawn words stay out");
    }
}

#[test]
fn outside_words_are_never_recorded_word_for_word() {
    let setting = setting();
    let letter = Body::In(In {
        source: "letter".into(),
        revision: 1,
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: "The ferry is late until the storm is over.".into(),
        at: setting.begin,
    });
    let mut seat = Pages {
        rows: vec![record(1, "in/letter@1", setting.begin, &letter)],
        done: vec![1],
        ..Pages::default()
    };
    let mut now = At(setting.begin);
    let (living, step, runs) = loop {
        let living = Living::new(setting.clone(), Arc::new(seat.clone())).unwrap();
        match block(living.next(&setting.owner, now)).unwrap() {
            Some(Todo::Ask(step, runs)) if step.key.0 == "life/reed/0/wake" => {
                break (living, step, runs);
            }
            Some(_) => go_on(&mut seat, &setting, &mut now, 1),
            None => now = block(living.wake_at(&setting.owner, now)).unwrap().unwrap(),
        }
    };
    let copy = "The ferry is late until the storm is over.";
    let one = |what: &str, hour: u32| json!({"at":format!("{hour}:00"),"until":format!("{hour}:30"),"place":"pier","what":what,"with":[]});
    let read = |tries: serde_json::Value| {
        let answer = json!({"tries":tries,"plans":[
            {"move":"new","purpose":copy,"next":null},
            {"move":"new","purpose":"Learn to row.","next":null}
        ],"comments":[]});
        let asked = [Asked {
            run: &runs.first,
            answer: &Json(answer.to_string()),
        }];
        living.read(&step, &asked)
    };
    let tries = json!([
        one("Watches the water.", 10),
        one(&format!("Writes: {copy}"), 11)
    ]);
    // They are asked once to use their own words.
    assert_eq!(read(tries.clone()).unwrap_err().0, memory::REASON);
    let [proposal] = <[_; 1]>::try_from(read(tries).unwrap()).unwrap();
    assert!(proposal.made_from.is_empty() && !proposal.body.0.contains("ferry"));
    assert!(
        proposal.body.0.contains("Watches the water.") && proposal.body.0.contains("Learn to row.")
    );
}

/// The next step of a character's first morning, whatever the others do before it.
fn first_morning(setting: &Setting, seat: &mut Pages) -> (Living, Step, contracts::run::Runs) {
    let mut now = At(setting.begin);
    loop {
        let living = Living::new(setting.clone(), Arc::new(seat.clone())).unwrap();
        match block(living.next(&setting.owner, now)).unwrap() {
            Some(Todo::Ask(step, runs)) if step.key.0 == "life/reed/0/wake" => {
                return (living, step, runs);
            }
            Some(_) => go_on(seat, setting, &mut now, 1),
            None => now = block(living.wake_at(&setting.owner, now)).unwrap().unwrap(),
        }
    }
}

fn posted(setting: &Setting, text: &str) -> Pages {
    let post = Body::In(In {
        source: "post".into(),
        revision: 1,
        author: "visitor".into(),
        to: vec![],
        text: text.into(),
        at: setting.begin,
    });
    Pages {
        rows: vec![record(1, "in/post@1", setting.begin, &post)],
        done: vec![1],
        ..Pages::default()
    }
}

#[test]
fn what_the_world_said_first_is_no_copy() {
    let mut setting = setting();
    let line = "Meet Kite at the pier and read the gauge at six.";
    setting.promises = vec![Promise {
        agents: vec!["reed".into(), "kite".into()],
        aim: line.into(),
        next: Next {
            at: at(0, 18, 0),
            place: "pier".into(),
            what: line.into(),
        },
        since: setting.begin,
    }];
    let (living, step, runs) = first_morning(&setting, &mut posted(&setting, line));
    let answer = json!({"tries":[],"plans":[],"comments":[]});
    let asked = [Asked {
        run: &runs.first,
        answer: &Json(answer.to_string()),
    }];
    let [proposal] = <[_; 1]>::try_from(living.read(&step, &asked).unwrap()).unwrap();
    assert!(proposal.body.0.contains(line), "their own promise is kept");
}

#[test]
fn without_outside_words_every_answer_is_recorded_as_it_was_given() {
    let setting = setting();
    let (living, step, runs) = first_morning(&setting, &mut Pages::default());
    let line = "The ferry is late until the storm is over.";
    let answer = json!({"tries":[{"at":"10:00","until":"11:00","place":"pier","what":line,"with":[]}],
        "plans":[{"move":"new","purpose":line,"next":null}],"comments":[]});
    let asked = [Asked {
        run: &runs.first,
        answer: &Json(answer.to_string()),
    }];
    let [proposal] = <[_; 1]>::try_from(living.read(&step, &asked).unwrap()).unwrap();
    assert_eq!(proposal.body.0.matches(line).count(), 2);
}

#[test]
fn a_post_taken_back_leaves_every_request_as_if_it_had_never_been() {
    let setting = setting();
    let asked = |mut seat: Pages| {
        let (_, _, runs) = first_morning(&setting, &mut seat);
        let all: Vec<_> = runs
            .iter()
            .map(|r| (r.instructions.clone(), r.input.clone()))
            .collect();
        all
    };
    let mut seat = posted(&setting, "The ferry is late until the storm is over.");
    let never = asked(Pages::default());
    assert_ne!(asked(seat.clone()), never);
    seat.rows.clear();
    seat.withdrawn = Some(SourceRef {
        id: "record:1".into(),
        revision: 1,
    });
    assert_eq!(asked(seat), never);
}

struct Talking;

impl News for Talking {
    fn items<'a>(&'a self, _: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn talking(&self) -> Vec<AgentId> {
        vec!["reed".into()]
    }
}

#[test]
fn a_character_talking_with_the_person_joins_no_light_exchange() {
    let setting = setting();
    let noon = at(0, 12, 0);
    let tick = Body::Tick(Tick {
        at: noon,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![Encounter {
            place: "cafe".into(),
            agents: ["kite".into(), "reed".into()],
            why: Meaning::Everyday,
            sought_by: None,
        }],
    });
    let mut seat = Pages {
        rows: vec![record(1, "tick", noon, &tick)],
        done: vec![1],
        ..Pages::default()
    };
    let open = |seat: &Pages| Living::new(setting.clone(), Arc::new(seat.clone())).unwrap();
    let next = |living: &Living| block(living.next(&setting.owner, At(noon))).unwrap();
    assert!(matches!(next(&open(&seat)), Some(Todo::Ask(..))));

    let Some(Todo::Ready(step, proposals)) = next(&open(&seat).with_news(Arc::new(Talking))) else {
        panic!("asked for words of someone who is busy talking");
    };
    let [proposal] = <[_; 1]>::try_from(proposals).unwrap();
    let written = Record {
        seq: 2,
        engine: step.engine,
        owner: step.owner,
        key: step.key,
        proposal,
    };
    let Some(Body::Open(passed)) = body(&written).unwrap() else {
        panic!("expected a meeting that never opened");
    };
    assert!(!passed.held);
    seat.rows.push(written);
    seat.done.push(2);
    let life = block(open(&seat).life()).unwrap();
    assert!(life.waiting.is_empty() && life.meeting.is_none() && life.chatted.is_empty());
}

fn refused(why: &str, change: impl FnOnce(&mut Setting)) {
    let mut setting = setting();
    check(&setting).unwrap();
    change(&mut setting);
    assert!(check(&setting).is_err(), "accepted {why}");
}

struct Post(Outside);

impl News for Post {
    fn items<'a>(&'a self, _: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async { Ok(vec![self.0.clone()]) })
    }
}

#[test]
fn a_withdrawn_letter_the_product_still_offers_is_not_chosen_again() {
    let setting = setting();
    let source = SourceRef {
        id: "letter".into(),
        revision: 1,
    };
    let letter = Outside::Words {
        source: source.clone(),
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: "The ferry is late.".into(),
        at: at(0, 0, 30),
    };
    let next = |withdrawn| {
        let seat = Pages {
            withdrawn,
            ..Pages::default()
        };
        let living = Living::new(setting.clone(), Arc::new(seat))
            .unwrap()
            .with_news(Arc::new(Post(letter.clone())));
        block(living.next(&setting.owner, At(at(0, 1, 0)))).unwrap()
    };
    assert!(matches!(next(None), Some(Todo::Ready(..))));
    assert!(next(Some(source)).is_none());
}

#[test]
fn a_setting_whose_step_keys_could_collide_is_refused() {
    for name in ["a/b", "a+b", "a#1", " a", ""] {
        refused("a character id that breaks a key", |s| {
            s.cast[0].id = name.into();
        });
        refused("a place id that breaks a key", |s| {
            s.places[0].id = name.into();
        });
    }
    refused("two characters with one id", |s| {
        s.cast[1].id = s.cast[0].id.clone();
    });
    refused("two places with one id", |s| {
        s.places[1].id = s.places[0].id.clone();
    });
}

#[test]
fn a_setting_that_points_at_nobody_or_nowhere_is_refused() {
    refused("a home that is no place", |s| {
        s.cast[0].home = "moon".into();
    });
    refused("a tie to a stranger", |s| s.ties[0].toward = "wren".into());
    refused("a tie to oneself", |s| {
        s.ties[0].toward = s.ties[0].from.clone();
    });
    refused("an aim of a stranger", |s| s.seeds[0].agent = "wren".into());
    refused("a road to nowhere", |s| s.travel_min[0].1 = "moon".into());
    let promise = |agents: &[&str], place: &str| Promise {
        agents: agents.iter().map(|a| (*a).to_owned()).collect(),
        aim: "Compare the charts.".into(),
        next: Next {
            at: at(1, 14, 0),
            place: place.into(),
            what: "Bring the old one.".into(),
        },
        since: at(0, 0, 0),
    };
    refused("a promise at no place", |s| {
        s.promises = vec![promise(&["kite", "reed"], "moon")];
    });
    refused("a promise with a stranger", |s| {
        s.promises = vec![promise(&["kite", "wren"], "pier")];
    });
    refused("a promise with oneself", |s| {
        s.promises = vec![promise(&["kite", "kite"], "pier")];
    });
}

#[test]
fn a_setting_with_impossible_hours_is_refused() {
    refused("a waking minute outside the day", |s| {
        s.cast[0].wakes = 1440
    });
    refused("a bedtime at the waking time", |s| {
        s.cast[0].sleeps = s.cast[0].wakes;
    });
    refused("a place that is never open", |s| {
        s.places[0].open = vec![(600, 600)];
    });
    refused("an opening past the end of a day", |s| {
        s.places[0].open = vec![(1320, 1560)];
    });
    let mut overnight = setting();
    overnight.places[0].open = vec![(1320, 120)];
    check(&overnight).unwrap();
    refused("a night without an end", |s| s.rules.min_sleep_ms = Ms::MAX);
    refused("a meeting without a turn", |s| s.rules.turns = 0);
}
