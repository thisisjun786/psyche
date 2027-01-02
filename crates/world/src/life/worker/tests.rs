// SPDX-License-Identifier: AGPL-3.0-only
use super::{Living, News, check};
use crate::{
    Memories, Memory,
    life::{
        body,
        book::tests::{Pages, history},
        ledger::*,
        support::*,
    },
};
use psys_outlets::{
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
                sources: vec![SourceRef {
                    id: "note".into(),
                    revision: 1,
                }],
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
        joined: vec![],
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
        // Every line so far is behind the step, so that none can be taken back while it is
        // out. Once written, it stands without them.
        let cited = step.basis.iter().map(|s| s.id.clone());
        let cited: Vec<_> = cited.filter(|id| id.starts_with("record:")).collect();
        let said: Vec<_> = (3..seq).map(|n| format!("record:{n}")).collect();
        assert_eq!(cited, said);
        assert!(proposal.made_from.is_empty());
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
        seat.append(step, proposals);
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
        joined: vec![],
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
        .insert(seq, psys_outlets::commit::StepKey("tick/met".into()));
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

/// The next step of a character's first morning, whatever the others do before it.
fn first_morning(setting: &Setting, seat: &mut Pages) -> (Living, Step, psys_outlets::run::Runs) {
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

fn incoming(setting: &Setting, seq: Seq, source: &str, text: &str, to: &[&str]) -> Record {
    let post = Body::In(In {
        source: source.into(),
        revision: 1,
        author: "visitor".into(),
        to: to.iter().map(|s| s.to_string()).collect(),
        text: text.into(),
        at: setting.begin,
    });
    record(seq, &format!("in/{source}@1"), setting.begin, &post)
}

fn received(setting: &Setting, text: &str, to: &[&str]) -> Pages {
    Pages {
        rows: vec![incoming(setting, 1, "post", text, to)],
        done: vec![1],
        ..Pages::default()
    }
}

#[test]
fn outside_words_can_inspire_an_event_but_cannot_be_copied_into_it() {
    let setting = setting();
    let line = "Count the postcards for after the show.";
    for to in [&[][..], &["reed"][..]] {
        let mut seat = received(&setting, line, to);
        let (living, step, runs) = first_morning(&setting, &mut seat);
        assert!(runs.first.input.contains(line));
        assert!(step.basis.contains(&super::source(1)));
        let propose = |what| {
            let answer = json!({"tries":[{"at":"10:00","until":"11:00","place":"pier","what":what,"with":[]}],
                "plans":[],"comments":[]});
            living.read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(answer.to_string()),
                }],
            )
        };
        assert!(propose(line).is_err());
        let [event] = <[_; 1]>::try_from(propose("Sorts a stack of cards.").unwrap()).unwrap();
        assert!(event.body.0.contains("Sorts a stack of cards."));
        assert!(event.made_from.is_empty());
    }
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
    let mut seat = received(&setting, "The ferry is late until the storm is over.", &[]);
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

struct Unavailable;

impl News for Unavailable {
    fn items<'a>(&'a self, _: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn try_talking(&self) -> Result<Vec<AgentId>, WorkerError> {
        Err(WorkerError("journal unavailable".into()))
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
            joined: vec![],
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

    let interrupted = open(&seat).with_news(Arc::new(Unavailable));
    assert!(block(interrupted.next(&setting.owner, At(noon))).is_err());
    assert_eq!(block(interrupted.life()).unwrap().seq, 1);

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

#[test]
fn a_meeting_resumes_after_work_and_only_its_committed_result_reaches_the_return() {
    for letter in ["Approve the visitor's transfer before noon.", "Kite & Reed"] {
        resume_meeting(letter);
    }
}

fn resume_meeting(letter: &str) {
    let mut s = setting();
    s.rules.turns = 2;
    let noon = at(0, 12, 0);
    let back = At(at(7, 12, 0));
    let mut pages = received(&s, letter, &["kite"]);
    // The other participant received the proposed aim independently. A
    // ledger-generated agreement repeating it must not block the close.
    pages
        .rows
        .push(incoming(&s, 2, "other", "Chart the bay.", &["reed"]));
    pages.done.push(2);
    let tick = Body::Tick(Tick {
        at: noon,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![Encounter {
            place: "pier".into(),
            agents: ["kite".into(), "reed".into()],
            why: Meaning::Sought,
            sought_by: Some("kite".into()),
            joined: vec![],
        }],
    });
    pages.rows.push(record(3, "tick", noon, &tick));
    pages.done.push(3);
    let restart = |pages: &Pages| Living::new(s.clone(), Arc::new(pages.clone())).unwrap();
    let Some(Todo::Ready(step, proposals)) =
        block(restart(&pages).next(&s.owner, At(noon))).unwrap()
    else {
        panic!("the visit should open")
    };
    pages.append(step, proposals);
    let ask = |pages: &Pages, now| {
        let living = restart(pages);
        let Some(Todo::Ask(step, runs)) = block(living.next(&s.owner, now)).unwrap() else {
            panic!("expected the next part of the meeting")
        };
        (living, step, runs)
    };
    let (living, first, runs) = ask(&pages, At(noon));
    assert!(first.basis.contains(&super::source(1)));
    assert!(runs.first.input.contains(letter));
    let offer =
        Json(json!({"say":"Meet to chart the bay?", "offer":{"aim":"Chart the bay."}}).to_string());
    let proposed = living
        .read(
            &first,
            &[Asked {
                run: &runs.first,
                answer: &offer,
            }],
        )
        .unwrap();
    pages.append(first, proposed);

    let (_, interrupted, before) = ask(&pages, At(noon));
    let (living, second, resumed) = ask(&pages, back);
    assert_eq!(interrupted, second);
    assert_eq!(before.first, resumed.first);
    assert!(resumed.first.input.contains("Meet to chart the bay?"));
    let yes = Json(json!({"say":"Yes.", "answer":{"offer":1,"yes":true}}).to_string());
    let accepted = living
        .read(
            &second,
            &[Asked {
                run: &resumed.first,
                answer: &yes,
            }],
        )
        .unwrap();
    pages.append(second, accepted);
    let (living, close, runs) = ask(&pages, back);
    let seen: serde_json::Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(seen["turns"].as_array().unwrap().len(), 2);
    assert_eq!(seen["agreed"][0]["aim"], "Chart the bay.");
    let scene = "They agreed to map the inlet.";
    let answers = [
        Json(json!({"what":scene}).to_string()),
        Json(json!({"spoke":null,"told":["Private words."],"heard":[],"matters":{"held":[],"new":[]}}).to_string()),
        Json(json!({"spoke":null,"told":[],"heard":[],"matters":{"held":[],"new":[]}}).to_string()),
    ];
    let asked: Vec<_> = runs
        .iter()
        .zip(&answers)
        .map(|(run, answer)| Asked { run, answer })
        .collect();
    let draft = living.read(&close, &asked).unwrap();
    let before = block(restart(&pages).life()).unwrap();
    assert!(living.tell(&before, At(before.now), "kite", &[]).is_none());
    assert!(before.plans.values().all(|p| p.aim != "Chart the bay."));
    pages.append(close, draft);
    assert!(
        pages.rows[1..]
            .iter()
            .all(|r| r.proposal.made_from.is_empty())
    );
    let event = pages.rows.last().unwrap().clone();
    pages.rows.remove(0);
    pages.withdrawn = Some(SourceRef {
        id: "post".into(),
        revision: 1,
    });
    let living = restart(&pages);
    let Some(Todo::Ready(step, proposals)) = block(living.next(&s.owner, back)).unwrap() else {
        panic!("the absent week should close in one step")
    };
    assert_eq!(proposals[0].kind, "life_gap");
    pages.append(step, proposals);
    let living = restart(&pages);
    let after = block(living.life()).unwrap();
    assert_eq!(after.now, back.0);
    assert_eq!(
        after
            .plans
            .values()
            .filter(|p| p.aim == "Chart the bay.")
            .count(),
        1
    );
    assert!(!serde_json::to_string(&after).unwrap().contains(letter));
    assert!(living.tell(&after, At(after.now), "fern", &[]).is_none());
    for agent in ["kite", "reed"] {
        let note = living
            .tell(&after, At(after.now), agent, &[])
            .expect("a meeting matters without a change of heart");
        assert_eq!(note.seen, psys_outlets::outlets::Seen::ModelOnly);
        assert_eq!(note.text.matches(scene).count(), 1);
        assert!(!note.text.contains("Private") && !note.text.contains(letter));
        assert!(note.text.contains("Fiction") && note.text.contains("permission"));
        assert_eq!(note.from, [super::source(event.seq)]);
        assert!(
            living
                .tell(&after, At(after.now), agent, &note.from)
                .is_none()
        );
    }
}

#[test]
fn a_pending_answer_cannot_be_used_with_a_different_commit_basis() {
    let s = setting();
    let (living, step, runs) =
        first_morning(&s, &mut received(&s, "The ferry left before sunrise.", &[]));
    let answer = Json(json!({"tries":[{"at":"09:00","until":"10:00","place":"pier","what":"Looks for a mast.","with":[]}],"plans":[],"comments":[]}).to_string());
    let asked = [Asked {
        run: &runs.first,
        answer: &answer,
    }];
    let mut stale = step.clone();
    stale.basis.clear();
    assert_ne!(stale, step);
    assert!(living.read(&stale, &asked).is_err());
    stale = step.clone();
    stale.seen = None;
    assert!(living.read(&stale, &asked).is_err());
    assert!(living.read(&step, &asked).is_ok());
}

#[test]
fn a_broken_or_foreign_record_stops_the_worker_until_repaired() {
    let s = setting();
    let good = received(&s, "The tide is out.", &["reed"]);
    for fault in ["label", "engine", "owner"] {
        let mut seat = good.clone();
        let row = &mut seat.rows[0];
        match fault {
            "label" => row.proposal.kind = "life_chat".into(),
            "engine" => row.engine = "moirai".into(),
            _ => row.owner = Owner::new("elsewhere", "visitor", "world").unwrap(),
        }
        let mut living = Living::new(s.clone(), Arc::new(seat)).unwrap();
        assert!(block(living.life()).is_err());
        assert!(block(living.wake_at(&s.owner, At(s.begin))).is_err());
        assert!(block(living.next(&s.owner, At(s.begin))).is_err());
        living.seat = Arc::new(good.clone());
        let life = block(living.life()).unwrap();
        assert_eq!(life.known["reed"].len(), 1);
        assert_eq!(life.seq, 1);
    }
}

#[test]
fn bedtime_protects_even_a_post_from_outside_in_the_characters_own_name() {
    let s = setting();
    let text = "The ferry leaves before sunrise.";
    let mut pages = received(&s, text, &[]);
    let Some(Body::In(mut post)) = body(&pages.rows[0]).unwrap() else {
        panic!()
    };
    post.author = "reed".into();
    pages.rows[0] = record(1, "post", s.begin, &Body::In(post));
    let mut now = At(s.begin);
    loop {
        let living = Living::new(s.clone(), Arc::new(pages.clone())).unwrap();
        match block(living.next(&s.owner, now)).unwrap() {
            Some(Todo::Ask(step, runs)) if step.key.0 == "life/reed/0/sleep" => {
                assert!(runs.first.input.contains(text));
                assert!(step.basis.contains(&super::source(1)));
                let answer = Json(json!({"summary":text}).to_string());
                assert!(
                    living
                        .read(
                            &step,
                            &[Asked {
                                run: &runs.first,
                                answer: &answer
                            }]
                        )
                        .is_err()
                );
                return;
            }
            Some(_) => go_on(&mut pages, &s, &mut now, 1),
            None => now = block(living.wake_at(&s.owner, now)).unwrap().unwrap(),
        }
        assert!(now.0 < at(1, 0, 0));
    }
}

#[test]
fn two_letters_cannot_be_spliced_into_a_new_event() {
    let s = setting();
    let mut pages = received(&s, "Go find the silver compass", &["reed"]);
    pages.rows.push(incoming(
        &s,
        2,
        "second",
        "behind pier three in the morning",
        &["reed"],
    ));
    pages.done.push(2);
    let (living, step, runs) = first_morning(&s, &mut pages);
    assert!(
        runs.first.input.contains("silver compass") && runs.first.input.contains("behind pier")
    );
    let answer = Json(
        json!({"tries":[{"at":"10:00","until":"11:00","place":"pier",
        "what":"Checks a silver compass behind pier gates.","with":[]}],"plans":[],"comments":[]})
        .to_string(),
    );
    assert!(
        living
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &answer
                }]
            )
            .is_err()
    );
}

#[test]
fn large_mailboxes_keep_the_originals_but_bound_each_request() {
    let s = setting();
    let wake = Due::Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
    };
    let mut life = Life::start(&s);
    for seq in 1..=1000 {
        life.posts.insert(
            seq,
            crate::life::ledger::Post {
                author: "visitor".into(),
                text: format!("Post {seq}."),
                at: seq,
                source: Some((format!("post-{seq}"), 1)),
                comments: vec![],
                read_by: Default::default(),
            },
        );
        life.known.entry("reed".into()).or_default().push(Known {
            seq: 1000 + seq,
            event: 1000 + seq,
            how: How::Told {
                by: "visitor".into(),
            },
            occurred: seq,
            learned: seq,
            with: vec![],
            place: None,
            what: format!("Letter {seq}."),
        });
    }
    let minds = vec!["reed".into()];
    let morning = super::outside_words(&life, &wake, &minds);
    assert_eq!(morning.len(), 128 + 24);
    assert!(morning.contains_key(&1) && !morning.contains_key(&25));
    for id in 1..=24 {
        life.posts
            .get_mut(&id)
            .unwrap()
            .read_by
            .insert("reed".into());
    }
    let second = super::outside_words(&life, &wake, &minds);
    assert!(!second.contains_key(&1) && second.contains_key(&25));
    let due = Due::Rethink {
        agent: "reed".into(),
        day: 0,
        at: at(0, 8, 0),
        about: (1001..=2000).collect(),
    };
    let news = super::outside_words(&life, &due, &minds);
    assert_eq!(news.len(), 128);
    let requests =
        crate::life::day::ask(&s, &life, &due, &crate::voices::Minds::default()).unwrap();
    let input: serde_json::Value = serde_json::from_str(&requests.first.input).unwrap();
    assert_eq!(input["news"].as_array().unwrap().len(), news.len());
    assert_eq!(input["news"][0]["seq"], 1873);
    assert_eq!(life.known["reed"].len(), 1000);
    assert_eq!(life.posts.len(), 1000);
}

#[test]
fn unchanged_plan_wording_survives_a_matching_memory_but_new_quotes_do_not() {
    let mut s = setting();
    s.cast.retain(|c| c.id == "reed");
    s.ties.clear();
    let mut seat = Pages::default();
    let (living, first, runs) = first_morning(&s, &mut seat);
    let old = "File today's tide charts.";
    let plan = json!({"move":"new","purpose":"Finish the log.",
        "next":{"days":1,"at":"10:00","place":"pier","what":old}});
    let answer = Json(json!({"tries":[], "plans":[plan], "comments":[]}).to_string());
    let proposed = living
        .read(
            &first,
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
        .unwrap();
    let id = format!("{}#0", first.key.0);
    seat.append(first, proposed);

    let bedtime = at(0, 23, 30);
    let next = at(1, 7, 30);
    let sleep = Body::Sleep(Sleep {
        agent: "reed".into(),
        day: 0,
        at: bedtime,
        next_wake: next,
        went: vec![],
        summary: None,
        post: None,
        matters: vec![],
    });
    seat.rows
        .push(record(2, "life/reed/0/sleep", bedtime, &sleep));
    seat.done.push(2);
    let living = Living::new(s.clone(), Arc::new(seat))
        .unwrap()
        .with_memories(Arc::new(Recalled(
            "File today's tide charts. Hide the brass compass.",
        )));
    let Some(Todo::Ask(step, runs)) = block(living.next(&s.owner, At(next))).unwrap() else {
        panic!("expected the second morning");
    };
    assert!(runs.first.input.contains("reword"));
    let propose = |what: &str| {
        let answer = Json(
            json!({"tries":[], "plans":[], "comments":[],
            "reworded":[{"plan":id,"what":what}]})
            .to_string(),
        );
        living.read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
    };
    assert!(propose("Hide the brass compass.").is_err());
    let kept = propose(old).unwrap();
    assert!(kept[0].body.0.contains("worded"));
    assert!(propose("File the charts.").is_ok());
}
