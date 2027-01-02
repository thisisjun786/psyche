// SPDX-License-Identifier: AGPL-3.0-only
//! What has to hold for a board and its longer looks whatever the model and the provider answer,
//! and however many processes work on it at once.
mod support;

use proptest::{collection::vec, prelude::*};
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Commit, Proposal, Record, StepKey},
    delayed::{Delayed, DelayedError, DelayedWork, Progress, Ticket},
    run::{CallProfile, Worker, WorkerError},
    seat_test::block,
};
use psys_world::space::{
    Advice, Look, Observer, Protocol, Reality, Space, Surroundings,
    board::{Board, Materials, Original, Reader, Versions},
    research::{Plan, Research},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use support::{Moved, Seat, step};

const DAY: u64 = 24 * 60 * 60 * 1000;
const WORDS: [&str; 5] = [
    "The ferry leaves on Monday.",
    "The ferry leaves on Tuesday.",
    "The ferry uses berth 4.",
    "Dogs pay half.",
    "Bring rope.",
];

fn owner() -> Owner {
    Owner::new("app", "Ada", "world").unwrap()
}

fn lab() -> Space {
    Space::new("lab", Reality::Real, Protocol::Observe).unwrap()
}

fn seat() -> Seat {
    let seat = Seat::default();
    block(seat.start("space/lab")).unwrap();
    seat
}

/// A folder. The version of a text is the text, without the slash that a version may not have.
#[derive(Default)]
struct Desk(Mutex<BTreeMap<String, String>>);

impl Desk {
    fn write(&self, id: &str, text: &str) {
        self.0.lock().unwrap().insert(id.into(), text.into());
    }
}

impl Materials for Desk {
    fn versions(&self, _: At) -> BoxFuture<'_, Result<Option<Versions>, WorkerError>> {
        let all = self.0.lock().unwrap().clone();
        Box::pin(async { Ok(Some(all)) })
    }
    fn open<'a>(
        &'a self,
        id: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Original>, WorkerError>> {
        let text = self.0.lock().unwrap().get(id).cloned();
        let original = text.map(|text| Original {
            address: format!("docs/{id}.md"),
            title: id.into(),
            text,
            at: At(7),
        });
        Box::pin(async { Ok(original) })
    }
}

struct Nothing;
impl Surroundings for Nothing {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async { Ok(Look::Nothing) })
    }
}

/// Each is a process of its own.
fn board(seat: &Seat, desk: &Arc<Desk>) -> Board {
    let shared: Arc<dyn Commit> = Arc::new(seat.clone());
    let watch = Observer::new(lab(), owner(), shared.clone(), Arc::new(Nothing)).unwrap();
    let profile = CallProfile::new("value", "none");
    Board::new(lab(), owner(), shared, watch, desk.clone(), profile).unwrap()
}

fn reader(seat: &Seat) -> Reader {
    Reader::new(lab(), owner(), Arc::new(seat.clone()))
}

/// Works until nothing is left and returns what the model was shown.
fn settle(seat: &Seat, board: &Board, reply: &dyn Fn(&Value) -> Value) -> Vec<Value> {
    let mut asked = vec![];
    let mut answer = |run: &psys_outlets::run::Private| {
        let input = serde_json::from_str(&run.input).unwrap();
        let answer = reply(&input).to_string();
        asked.push(input);
        answer
    };
    while !matches!(
        step(seat, board, &owner(), At(10), &mut answer),
        Moved::Quiet
    ) {}
    asked
}

fn text(words: &BTreeSet<usize>) -> String {
    let words: Vec<_> = words.iter().map(|n| WORDS[*n]).collect();
    words.join(" ")
}

#[test]
fn more_than_a_hundred_entries_are_taken_in_one_day() {
    let (seat, desk) = (seat(), Arc::new(Desk::default()));
    let board = board(&seat, &desk);
    settle(&seat, &board, &|_| panic!("nothing was there"));
    for n in 0..250 {
        desk.write(&format!("d{n}"), &format!("{} {n}", WORDS[n % WORDS.len()]));
    }
    let asked = settle(
        &seat,
        &board,
        &|_| json!({"topic":"t","gist":"g","facts":[],"research":null}),
    );
    assert_eq!(asked.len(), 250);
    let pinned = block(reader(&seat).pinned()).unwrap();
    assert_eq!(pinned.len(), 250);
    assert!(pinned.iter().all(|one| one.grasp.is_some()));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Whatever the model answers, each quote stands in the text of its version, and the quotes
    /// that the next question starts from are those of a plain count over all versions.
    #[test]
    fn what_a_board_holds_is_always_in_the_original(
        edits in vec((prop_oneof![4 => Just(0_usize), 1 => 1_usize..3], proptest::collection::btree_set(0..WORDS.len(), 0..5)), 1..10),
        // The quotes an answer claims and whose place each takes. Both may be made up.
        claims in vec(vec((0..WORDS.len(), proptest::option::weighted(0.8, 0_usize..2)), 0..6), 10),
        burst in vec(proptest::bool::weighted(0.2), 10),
    ) {
        let (seat, desk) = (seat(), Arc::new(Desk::default()));
        let boards = [board(&seat, &desk), board(&seat, &desk)];
        settle(&seat, &boards[0], &|_| panic!("nothing was there"));
        // An identity with a slash would share its sources with another one.
        let ids = ["ferry", "crane", "a/b"];
        let mut standing = BTreeMap::<String, Vec<String>>::new();
        for (n, (((id, words), claims), burst)) in
            edits.into_iter().zip(claims).zip(burst).enumerate()
        {
            desk.write(ids[id], &text(&words));
            if burst {
                continue;
            }
            // Asking a board what to do proposes and writes nothing.
            let rows = seat.rows("space/lab", &owner());
            let _ = block(boards[n % 2].next(&owner(), At(10))).unwrap();
            prop_assert_eq!(rows, seat.rows("space/lab", &owner()));
            let asked = settle(&seat, &boards[n % 2], &|_| {
                let facts: Vec<_> = claims
                    .iter()
                    .map(|(n, old)| json!({"quote":WORDS[*n],"replaces":old}))
                    .collect();
                json!({"topic":"t","gist":"g","facts":facts,"research":null})
            });
            for input in asked {
                let id = input["id"].as_str().unwrap();
                prop_assert!(!id.contains('/'));
                let before = input["before"].as_array().unwrap().iter();
                let before: Vec<_> = before.map(|b| b["quote"].as_str().unwrap()).collect();
                let holds = standing.entry(id.into()).or_default();
                prop_assert_eq!(&before, &*holds);
                let pinned = block(reader(&seat).pinned()).unwrap();
                let pinned = pinned.iter().find(|one| {
                    one.id == id && Some(one.number) == input["number"].as_u64()
                });
                let (_, grasp) = pinned.unwrap().grasp.as_ref().unwrap();
                let text = input["text"].as_str().unwrap();
                for fact in &grasp.facts {
                    prop_assert!(text.contains(&fact.quote));
                    prop_assert!(!holds.contains(&fact.quote), "told twice");
                    prop_assert!(fact.replaces.iter().all(|old| holds.contains(old)));
                }
                for gone in &grasp.ended {
                    prop_assert!(holds.contains(gone) && !text.contains(gone.as_str()));
                }
                let replaced = grasp.facts.iter().filter_map(|fact| fact.replaces.clone());
                let over: Vec<_> = replaced.chain(grasp.ended.clone()).collect();
                let once: BTreeSet<_> = over.iter().collect();
                prop_assert_eq!(once.len(), over.len(), "one quote ended twice");
                holds.retain(|quote| !over.contains(quote));
                holds.extend(grasp.facts.iter().map(|fact| fact.quote.clone()));
            }
        }
    }

    /// What a fictional space came to is no advice, and neither is a record that does not say
    /// whether its space is real.
    #[test]
    fn only_a_real_room_gives_advice(
        reality in prop_oneof![
            Just(None), Just(Some("real")), Just(Some("fiction")), "[a-z]{0,8}".prop_map(|_| None),
        ],
        kind in prop_oneof![Just("space_advice"), Just("space_grasp")],
        answer in "[a-z ]{1,20}",
    ) {
        let mut body = json!({"v":1,"space":"s","answer":answer,"points":[],"conditions":[],
            "disputes":[],"unknowns":[]});
        if let Some(reality) = reality {
            body["reality"] = json!(reality);
        }
        let record = Record {
            seq: 1,
            engine: "space/s".into(),
            owner: owner(),
            key: StepKey("k".into()),
            proposal: Proposal {
                kind: kind.into(),
                at: At(1),
                body: Json(body.to_string()),
                made_from: vec![],
            },
        };
        let real = reality == Some("real") && kind == "space_advice";
        prop_assert_eq!(Advice::of(&record).is_some(), real);
    }
}

/// What the provider does with the next call.
#[derive(Clone, Copy, Debug)]
enum Luck {
    Good,
    Wait,
    Later,
    Unknown,
    Refused,
}

/// A provider that keeps what it was given until it is told to forget it.
#[derive(Default)]
struct Slow {
    luck: Mutex<Vec<Luck>>,
    handed: Mutex<Vec<(String, Luck)>>,
    forgotten: Mutex<BTreeSet<String>>,
}

impl Slow {
    fn luck(&self) -> Luck {
        self.luck.lock().unwrap().pop().unwrap_or(Luck::Good)
    }
}

impl Delayed for Slow {
    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
        let luck = self.luck();
        let mut handed = self.handed.lock().unwrap();
        handed.push((work.input.clone(), luck));
        let ticket = Ticket(format!("t{}", handed.len()));
        Box::pin(async move {
            match luck {
                Luck::Good | Luck::Wait => Ok(ticket),
                Luck::Later => Err(DelayedError::Later { after_ms: Some(5) }),
                Luck::Unknown => Err(DelayedError::Unknown),
                Luck::Refused => Err(DelayedError::Refused("no")),
            }
        })
    }
    fn look<'a>(
        &'a self,
        ticket: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        let luck = self.luck();
        let gone = self.forgotten.lock().unwrap().contains(&ticket.0);
        Box::pin(async move {
            match luck {
                _ if gone => Err(DelayedError::Gone),
                Luck::Good | Luck::Refused => Ok(Progress::Done {
                    text: format!("The answer of {}.", ticket.0),
                    usage: Default::default(),
                }),
                Luck::Wait => Ok(Progress::Running),
                Luck::Later => Err(DelayedError::Later { after_ms: Some(5) }),
                Luck::Unknown => Err(DelayedError::Unknown),
            }
        })
    }
    fn cancel<'a>(
        &'a self,
        _: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        unreachable!("nobody takes a question back")
    }
    fn forget<'a>(
        &'a self,
        ticket: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<(), DelayedError>> {
        let luck = self.luck();
        Box::pin(async move {
            match luck {
                Luck::Good | Luck::Wait | Luck::Refused => {
                    self.forgotten.lock().unwrap().insert(ticket.0.clone());
                    Ok(())
                }
                Luck::Later => Err(DelayedError::Later { after_ms: Some(5) }),
                Luck::Unknown => Err(DelayedError::Unknown),
            }
        })
    }
}

fn research(seat: &Seat, provider: &Arc<Slow>) -> Research {
    let plan = Plan {
        model: "deep".into(),
        effort: "high".into(),
        max_output: 100,
    };
    let seat = Arc::new(seat.clone());
    Research::new(lab(), owner(), seat, provider.clone(), plan)
}

/// A board on which each of these documents leaves a question open.
fn questions(ids: &[&str]) -> Seat {
    let (seat, desk) = (seat(), Arc::new(Desk::default()));
    let board = board(&seat, &desk);
    settle(&seat, &board, &|_| panic!("nothing was there"));
    for id in ids {
        desk.write(id, &format!("{id} uses berth 4."));
    }
    settle(
        &seat,
        &board,
        &|input| json!({"topic":"t","gist":"g","facts":[],"research":input["id"]}),
    );
    seat
}

fn answers(seat: &Seat) -> BTreeMap<String, String> {
    let pinned = block(reader(seat).pinned()).unwrap().into_iter();
    pinned
        .filter_map(|one| Some((one.id.clone(), one.answer?.1)))
        .collect()
}

/// The tickets that a record remembers, by the document each belongs to.
fn tickets(seat: &Seat) -> BTreeMap<String, String> {
    let rows = seat.rows("space/lab", &owner()).into_iter();
    let bodies = rows.map(|row| serde_json::from_str::<Value>(&row.proposal.body.0).unwrap());
    bodies
        .filter_map(|body| {
            let ticket = body["ticket"].as_str()?;
            Some((ticket.to_owned(), body["id"].as_str()?.to_owned()))
        })
        .collect()
}

fn asked_about(input: &str) -> String {
    let input: Value = serde_json::from_str(input).unwrap();
    input["question"].as_str().unwrap().to_owned()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A question is handed in again only if the provider surely did not take it. Nothing is
    /// forgotten there while its answer could still be lost, and a withdrawn original is
    /// forgotten and leaves no answer.
    #[test]
    fn a_question_is_handed_in_once_and_its_answer_is_never_lost(
        luck in vec(prop_oneof![
            3 => Just(Luck::Good), 1 => Just(Luck::Wait), 1 => Just(Luck::Later),
            1 => Just(Luck::Unknown), 1 => Just(Luck::Refused),
        ], 0..20),
        processes in vec(0_usize..3, 1..20),
        gone in proptest::option::of(0_usize..20),
    ) {
        let seat = questions(&["ferry", "crane"]);
        let slow = Arc::new(Slow { luck: Mutex::new(luck), ..Slow::default() });
        let all = [(); 3].map(|()| research(&seat, &slow));
        let mut now = 1_000;
        let long = processes.len();
        for (n, process) in processes.into_iter().chain((0..30).map(|n| n % 3)).enumerate() {
            if gone == Some(n) {
                seat.withdraw("external/ferry");
            }
            // A restart forgets what it was told to wait for.
            let next = if n % 4 == 3 { &research(&seat, &slow) } else { &all[process] };
            block(next.advance(At(now), &Cancel::default())).unwrap();
            now += if n < long { 60_000 } else { DAY / 4 };
            let mut settled = BTreeSet::new();
            for (input, luck) in &*slow.handed.lock().unwrap() {
                let id = asked_about(input);
                prop_assert!(!settled.contains(&id), "{id} was handed in again");
                if !matches!(luck, Luck::Later) {
                    settled.insert(id);
                }
            }
            let (answers, tickets) = (answers(&seat), tickets(&seat));
            for ticket in &*slow.forgotten.lock().unwrap() {
                let id = &tickets[ticket];
                let withdrawn = id == "ferry" && gone.is_some_and(|at| at <= n);
                prop_assert!(withdrawn || answers.contains_key(id), "the answer on {id} is lost");
            }
        }
        // In the end the provider keeps nothing.
        prop_assert_eq!(slow.forgotten.lock().unwrap().len(), tickets(&seat).len());
        if gone.is_some_and(|at| at < long + 30) {
            prop_assert!(!answers(&seat).contains_key("ferry"));
        }
    }
}

/// Several processes reach the same open questions at the same moment, and an original is
/// withdrawn on the way.
#[test]
fn processes_at_the_same_time_hand_in_each_question_once() {
    for round in 0..60_u64 {
        let ids = ["ferry", "crane", "rope", "fees"];
        let seat = questions(&ids);
        let slow = Arc::new(Slow::default());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let (seat, slow) = (&seat, &slow);
                scope.spawn(move || {
                    let one = research(seat, slow);
                    for minute in 0..8 {
                        // The clocks run apart, so that a hold of one is over for another.
                        let now = At(1_000 + minute * 60_001);
                        block(one.advance(now, &Cancel::default())).unwrap();
                    }
                });
            }
            scope.spawn(|| {
                (0..round * 50).for_each(|_| std::hint::spin_loop());
                seat.withdraw("external/ferry");
            });
        });
        // What one process left to another that was still at it.
        let last = research(&seat, &slow);
        for day in 2..5 {
            block(last.advance(At(day * DAY), &Cancel::default())).unwrap();
        }
        let handed = slow.handed.lock().unwrap();
        let once: BTreeSet<_> = handed.iter().map(|(input, _)| asked_about(input)).collect();
        assert_eq!(once.len(), handed.len(), "handed in twice");
        let answers = answers(&seat);
        assert_eq!(
            answers.keys().collect::<Vec<_>>(),
            ["crane", "fees", "rope"]
        );
        for (id, answer) in answers {
            let ticket = answer.strip_prefix("The answer of ").unwrap();
            let ticket = ticket.strip_suffix('.').unwrap();
            assert_eq!(tickets(&seat)[ticket], id, "the answer of another question");
        }
        assert_eq!(slow.forgotten.lock().unwrap().len(), handed.len());
    }
}
