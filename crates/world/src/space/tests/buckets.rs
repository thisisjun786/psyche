// SPDX-License-Identifier: AGPL-3.0-only
//! Many spaces at once: what is only supposed, what was stopped, what one space hands to
//! another and several lives side by side.
use super::*;
use crate::space::board::{
    Reader,
    tests::{Desk, board, grasped, lab, reader, work},
};
use psys_outlets::{FileRef, commit::Refusal};

fn supposing() -> Space {
    space("plan", Reality::Hypothetical, Protocol::BlindRound)
}

fn minutes(seat: &Seat, space: Space) -> Minutes {
    Minutes::new(space, support::owner(), Arc::new(seat.clone()))
}

/// Takes the next step of a worker under its own owner.
fn as_own(
    seat: &Seat,
    worker: &dyn Worker,
    owner: &Owner,
    now: At,
    reply: &dyn Fn(&Private) -> Value,
) -> Option<usize> {
    let todo = block(worker.next(owner, now)).unwrap()?;
    let (committed, asked) = hand_in(seat, worker, todo, now, reply);
    assert!(matches!(committed, Committed::Written(_)), "{committed:?}");
    Some(asked)
}

fn hand_in(
    seat: &Seat,
    worker: &dyn Worker,
    todo: Todo,
    now: At,
    reply: &dyn Fn(&Private) -> Value,
) -> (Committed, usize) {
    let step = support::step(&todo).clone();
    let Claimed::Yours(claim) = block(seat.claim(step.clone(), now, 10, 3)).unwrap() else {
        panic!("no claim on {}", step.key.0)
    };
    let (rows, asked) = match todo {
        Todo::Ready(_, rows) => (rows, 0),
        Todo::Ask(_, runs) => {
            let answers = runs.iter().map(|run| Json(reply(run).to_string()));
            let answers: Vec<_> = answers.collect();
            let asked = runs.iter().zip(&answers);
            let asked: Vec<_> = asked.map(|(run, answer)| Asked { run, answer }).collect();
            (worker.read(&step, &asked).unwrap(), asked.len())
        }
    };
    (block(seat.commit(claim, rows)).unwrap(), asked)
}

#[test]
fn a_core_without_spaces_runs_none_and_asks_nobody() {
    assert_eq!(Kernel::default().running().count(), 0);
    assert_eq!(Kernel::default().unattended().count(), 0);
}

#[test]
fn what_is_only_supposed_comes_back_labelled_and_never_as_advice() {
    let place = start(&["space/plan"]);
    let seat = &place.1;
    let plan = room(seat, supposing(), vec![matter("move")]);
    let sent = drive(seat, &plan, NOON, &reply);
    assert_eq!(sent.len(), 3);
    for run in &sent {
        assert!(run.instructions.starts_with("This is a supposition."));
    }
    let made = rows(seat, "space/plan");
    assert!(made.iter().all(|row| Advice::of(row).is_none()));
    let proposal = made.iter().find_map(Supposition::of).unwrap();
    assert_eq!(proposal.reality(), Reality::Hypothetical);
    assert_eq!(json!(proposal)["reality"], "hypothetical");
    assert_eq!(proposal.questions, ["The new price."]);
    let all = block(minutes(seat, supposing()).all()).unwrap();
    assert_eq!(all[0].reality, Reality::Hypothetical);
    assert_eq!(all[0].end, Some(End::Supposed(proposal)));
    // Advice says nothing of a supposition either way round.
    let place = start(&["space/advisory"]);
    drive(
        &place.1,
        &room(&place.1, advisory(), vec![matter("move")]),
        NOON,
        &reply,
    );
    let made = rows(&place.1, "space/advisory");
    assert!(made.iter().any(|row| Advice::of(row).is_some()));
    assert!(made.iter().all(|row| Supposition::of(row).is_none()));
}

#[test]
fn a_supposed_space_never_turns_real_and_keeps_nothing_that_was_withdrawn() {
    let place = start(&["space/plan"]);
    let seat = &place.1;
    drive(
        seat,
        &room(seat, supposing(), vec![matter("move")]),
        NOON,
        &reply,
    );
    for other in [Reality::Real, Reality::Fiction] {
        let turned = space("plan", other, Protocol::BlindRound);
        let turned = room(seat, turned, vec![matter("next")]);
        let refused = block(turned.next(&support::owner(), NOON));
        assert!(refused.is_err_and(|e| e.0.contains("settled")));
    }
    assert!(supposing().with_withdrawal(Withdrawal::Keep).is_err());
    place.withdraw("ask");
    assert_eq!(kinds(seat, "space/plan"), ["space_made"]);
}

/// Three members read copies, versions and quotes of the same document.
#[test]
fn three_who_read_the_same_original_are_one_piece_of_evidence() {
    let ask = |evidence: Vec<Evidence>, quotes: [&'static str; 3]| {
        let place = start(&["space/desk"]);
        let members = ["ada", "ben", "cy"].map(String::from).to_vec();
        let desk = space("desk", Reality::Real, Protocol::BlindRound);
        let question = Matter {
            evidence,
            ..matter("move")
        };
        let desk = Room::new(
            desk,
            support::owner(),
            members,
            Arc::new(place.1.clone()),
            CallProfile::new("scripted", "low"),
            Arc::new(vec![question]),
        );
        let same = |run: &Private| {
            let me = run.lane.0.rsplit('/').next().unwrap();
            let n = ["ada", "ben", "cy"].iter().position(|id| *id == me);
            let point =
                n.map(|n| json!({"claim":"It costs a fee.","evidence":[me],"quote":quotes[n]}));
            let points: Vec<_> = point.into_iter().collect();
            let mut answer =
                json!({"answer":"Wait.","points":points,"conditions":[],"unknowns":[]});
            if run.label == "space_advice" {
                answer["disputes"] = json!([]);
            }
            answer
        };
        let sent = drive(&place.1, &desk.unwrap(), NOON, &same);
        let advice = rows(&place.1, "space/desk").iter().find_map(Advice::of);
        (
            advice.unwrap().originals,
            sent.last().unwrap().input.clone(),
        )
    };
    let of = |id: &str, source: &str, text: &str| Evidence {
        source: src(source),
        ..evidence(id, text, &[id])
    };
    let copy = format!("  {FEE}\n");
    let (one, shown) = ask(
        vec![
            of("ada", "external/terms/lab/1", FEE),
            of(
                "ben",
                "external/terms/desk/2",
                "Since May: cancelling costs a fee of 300 euros.",
            ),
            of("cy", "file/copy", &copy),
        ],
        [
            "a fee of 300 euros",
            "a fee of 300 euros",
            "a fee of 300 euros",
        ],
    );
    assert_eq!(one, 1);
    assert_eq!(shown.matches(r#""same_original_as":"ada""#).count(), 2);
    let (three, shown) = ask(
        vec![
            of("ada", "external/terms/lab/1", FEE),
            of("ben", "external/load/lab/1", TRAFFIC),
            of("cy", "ingest:12/3", "Another mail mentions the 14th."),
        ],
        [
            "a fee of 300 euros",
            "40 requests a second",
            "mentions the 14th",
        ],
    );
    assert_eq!(three, 3);
    assert!(!shown.contains("same_original_as"));
    // What was never found in the evidence is no evidence, however many say it.
    let all = || {
        vec![
            of("ada", "a", FEE),
            of("ben", "b", TRAFFIC),
            of("cy", "c", "Nothing."),
        ]
    };
    assert_eq!(ask(all(), ["made up words"; 3]).0, 0);
}

#[test]
fn a_conclusion_that_comes_after_the_stop_is_never_current() {
    for reality in [Reality::Hypothetical, Reality::Real] {
        let branch = || space("plan", reality, Protocol::BlindRound);
        let place = start(&["space/plan"]);
        let seat = &place.1;
        let rings = Arc::new(AtomicU64::new(0));
        let bell = rings.clone();
        let voices = Told::new(&[]);
        let plan = room(seat, branch(), vec![matter("move"), matter("other")])
            .with_voices(voices.clone())
            .on_ended(move || {
                bell.fetch_add(1, Ordering::SeqCst);
            });
        // The opinions are in, and the comparison is out.
        for _ in 0..2 {
            assert!(step(seat, &plan, NOON, &reply, &mut vec![]));
        }
        let late = block(plan.next(&support::owner(), NOON)).unwrap().unwrap();
        let stop = || {
            let seat = Arc::new(seat.clone());
            Stop::new(branch(), support::owner(), seat, "move").unwrap()
        };
        assert!(block(stop().pending()).unwrap());
        assert!(drive(seat, &stop(), NOON, &|_| panic!("asked a model")).is_empty());
        assert!(!block(stop().pending()).unwrap());
        let (refused, _) = hand_in(seat, &plan, late, NOON, &reply);
        assert_eq!(refused, Committed::Refused(Refusal::Changed));
        // The same room and one after a restart go on with the next matter alone.
        let asked = drive(seat, &plan, NOON, &reply);
        assert_eq!(asked.len(), 3);
        let again = room(seat, branch(), vec![matter("move"), matter("other")]);
        assert!(drive(seat, &again, NOON, &reply).is_empty());
        let all = block(minutes(seat, branch()).all()).unwrap();
        assert_eq!((all.len(), all[0].matter.as_str()), (1, "other"));
        assert_eq!(rings.load(Ordering::SeqCst), 1);
        let ended = voices.ended.lock().unwrap();
        assert!(ended.iter().all(|end| end.scene.id == "space/plan/other"));
        // Whoever looks it up still finds what was said.
        let kept = rows(seat, "space/plan");
        assert!(kept.iter().any(|row| row.key.0 == "move/opinions"));
    }
}

#[test]
fn a_supposition_that_failed_says_nothing_to_anyone() {
    for (reality, told) in [(Reality::Hypothetical, 0), (Reality::Real, 1)] {
        let place = start(&["space/plan"]);
        let seat = &place.1;
        let branch = || space("plan", reality, Protocol::BlindRound);
        let voices = Told::new(&[]);
        let plan = room(seat, branch(), vec![matter("move")]).with_voices(voices.clone());
        assert!(step(seat, &plan, NOON, &reply, &mut vec![]));
        let todo = block(plan.next(&support::owner(), NOON)).unwrap().unwrap();
        let step = support::step(&todo).clone();
        let Claimed::Yours(claim) = block(seat.claim(step.clone(), NOON, 10, 3)).unwrap() else {
            panic!("no claim")
        };
        block(seat.commit(claim, plan.give_up(&step))).unwrap();
        assert!(drive(seat, &plan, NOON, &reply).is_empty());
        assert_eq!(block(minutes(seat, branch()).all()).unwrap().len(), told);
        assert_eq!(voices.ended.lock().unwrap().len(), told);
    }
}

/// The board of `lab` hands what changed to the room `desk`.
fn linked(seat: &Seat) -> (Arc<Linked>, Room) {
    let agenda = Linked::new("desk", Arc::new(Vec::<Matter>::new()));
    let agenda = Arc::new(agenda.from("lab", "What does this change?", Arc::new(reader(seat))));
    let room = Room::new(
        desk(),
        support::owner(),
        vec!["ada".into(), "ben".into()],
        Arc::new(seat.clone()),
        CallProfile::new("scripted", "low"),
        agenda.clone(),
    );
    (agenda, room.unwrap())
}

fn desk() -> Space {
    space("desk", Reality::Real, Protocol::BlindRound)
}

/// Agrees and quotes nothing.
fn nod(run: &Private) -> Value {
    let mut answer = json!({"answer":"Tell the guests.","points":[],"conditions":[],"unknowns":[]});
    if run.label == "space_advice" {
        answer["disputes"] = json!([]);
    }
    answer
}

const MONDAY: &str = "The ferry leaves on Monday.";
const TUESDAY: &str = "The ferry leaves on Tuesday.";

fn place() -> (Place, Arc<Desk>) {
    let place = start(&["space/lab", "space/desk", "space/last"]);
    let docs = Arc::new(Desk::default());
    docs.write("ferry", "An old plan.");
    work(&place.1, &board(&place.1, &docs), &|_| {
        panic!("nothing changed")
    });
    (place, docs)
}

#[test]
fn a_change_reaches_the_next_space_once_and_without_a_memory() {
    let (place, docs) = place();
    let seat = &place.1;
    assert!(drive(seat, &linked(seat).1, NOON, &nod).is_empty());
    docs.write("ferry", MONDAY);
    work(seat, &board(seat, &docs), &|_| grasped(json!([])));
    let sent = drive(seat, &linked(seat).1, NOON, &nod);
    assert_eq!(sent.len(), 3);
    // It gets the words of the document and nothing that a model made of them.
    assert!(sent[0].input.contains(MONDAY) && sent[0].input.contains("What does this change?"));
    assert!(!sent[0].input.contains("When the ferry leaves."));
    // Another process, the same again and a look that found no change ask nobody.
    for _ in 0..3 {
        work(seat, &board(seat, &docs), &|_| panic!("nothing changed"));
        assert!(drive(seat, &linked(seat).1, NOON, &nod).is_empty());
    }
    let (agenda, _) = linked(seat);
    let told = || {
        let minutes = minutes(seat, desk()).with_agenda(agenda.clone());
        block(minutes.all()).unwrap()
    };
    let first = told();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].cause.as_ref().unwrap().id, "lab/ferry/1");

    // Another version overtakes the answer before anyone has read it.
    docs.write("ferry", TUESDAY);
    let mut rest = vec![];
    while let Some(asked) = as_own(
        seat,
        &board(seat, &docs),
        &support::owner(),
        At(10),
        &|_| grasped(json!([])),
    ) {
        rest.push(told().len());
        if asked > 0 {
            break;
        }
    }
    assert!(rest.contains(&0), "the old answer stayed: {rest:?}");
    assert_eq!(drive(seat, &linked(seat).1, NOON, &nod).len(), 3);
    let last = told();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].cause.as_ref().unwrap().id, "lab/ferry/2");
    // The document is forgotten, and so is every answer about it.
    place.withdraw("external/ferry");
    for n in [1, 2] {
        place.withdraw(&format!("external/ferry/lab/{n}"));
    }
    assert!(told().is_empty());
    assert!(drive(seat, &linked(seat).1, NOON, &nod).is_empty());
}

#[test]
fn a_cause_that_comes_back_to_a_space_goes_no_further() {
    let (place, docs) = place();
    let seat = &place.1;
    docs.write("ferry", MONDAY);
    work(seat, &board(seat, &docs), &|_| grasped(json!([])));
    let of = |room: &str, agenda: Arc<Linked>| {
        let space = space(room, Reality::Real, Protocol::BlindRound);
        Room::new(
            space,
            support::owner(),
            vec!["ada".into(), "ben".into()],
            Arc::new(seat.clone()),
            CallProfile::new("scripted", "low"),
            agenda,
        )
        .unwrap()
    };
    let none = || Arc::new(Vec::<Matter>::new());
    let concluded = |room: &str, agenda: &Arc<Linked>| {
        let space = space(room, Reality::Real, Protocol::BlindRound);
        Arc::new(Concluded::new(room, minutes(seat, space), agenda.clone()))
    };
    // A document reaches A, A reaches B, and B would reach A again.
    let first =
        Arc::new(Linked::new("desk", none()).from("lab", "What now?", Arc::new(reader(seat))));
    let second = Linked::new("last", none()).from("desk", "And then?", concluded("desk", &first));
    let second = Arc::new(second);
    let round =
        Linked::new("desk", first.clone()).from("last", "Again?", concluded("last", &second));
    let round = Arc::new(round);
    for _ in 0..3 {
        drive(seat, &of("desk", round.clone()), NOON, &nod);
        drive(seat, &of("last", second.clone()), NOON, &nod);
    }
    for (room, through) in [("desk", vec!["lab"]), ("last", vec!["lab", "desk"])] {
        let space = space(room, Reality::Real, Protocol::BlindRound);
        let all = block(minutes(seat, space).all()).unwrap();
        assert_eq!(all.len(), 1, "{room}");
        let passed = all[0].cause.as_ref().unwrap();
        assert_eq!(
            (passed.id.as_str(), &passed.through),
            (
                "lab/ferry/1",
                &through.into_iter().map(String::from).collect()
            )
        );
    }
    // The second room hears of the proposal as one, and its evidence is the document itself.
    let asked = block(second.matters(NOON)).unwrap();
    assert!(
        asked[0]
            .question
            .contains("no fact and no evidence: Tell the guests.")
    );
    assert_eq!(asked[0].evidence[0].text, MONDAY);
}

/// What a room hands on keeps what qualifies it, and a room without one shared answer hands on
/// what each member proposes.
#[test]
fn a_proposal_reaches_the_next_space_whole() {
    let advice = "evidence: Leave on the 15th.\nOn condition: ";
    for (protocol, says) in [
        (
            Protocol::DraftCritiqueRevise,
            ["ada: ada-again", "ben: ben-again"],
        ),
        (
            Protocol::BlindRound,
            [advice, "\nStill open: The new price."],
        ),
    ] {
        let (place, docs) = place();
        let seat = &place.1;
        docs.write("ferry", MONDAY);
        work(seat, &board(seat, &docs), &|_| grasped(json!([])));
        let desk = || space("desk", Reality::Real, protocol);
        let none = || Arc::new(Vec::<Matter>::new());
        let asks = Linked::new("desk", none()).from("lab", "What now?", Arc::new(reader(seat)));
        let asks = Arc::new(asks);
        let room = Room::new(
            desk(),
            support::owner(),
            vec!["ada".into(), "ben".into()],
            Arc::new(seat.clone()),
            CallProfile::new("scripted", "low"),
            asks.clone(),
        );
        let sent = drive(seat, &room.unwrap(), NOON, &reply);
        assert!(!sent.is_empty());
        let all = block(minutes(seat, desk()).all()).unwrap();
        assert!(all[0].end.is_some(), "{all:?}");
        let concluded = Arc::new(Concluded::new("desk", minutes(seat, desk()), asks));
        let last = Linked::new("last", none()).from("desk", "And then?", concluded);
        let asked = block(last.matters(NOON)).unwrap();
        let question = &asked[0].question;
        assert!(question.contains("no fact and no evidence"), "{question}");
        for part in says {
            assert!(question.contains(part), "{question}");
        }
        assert_eq!(asked[0].evidence[0].text, MONDAY);
    }
}

#[test]
fn two_boards_on_one_folder_ask_a_model_once_about_the_same_words() {
    let (place, docs) = place();
    let seat = &place.1;
    block(seat.start("space/twin")).unwrap();
    let twin = || {
        let twin = space("twin", Reality::Real, Protocol::Observe);
        let seat: Arc<dyn Commit> = Arc::new(seat.clone());
        let garden = Arc::new(Garden(AtomicU64::new(0)));
        let watch = Observer::new(twin.clone(), support::owner(), seat.clone(), garden);
        let peer = Reader::new(lab(), support::owner(), seat.clone());
        let profile = CallProfile::new("value", "none");
        let owner = support::owner();
        let board = board::Board::new(twin, owner, seat, watch.unwrap(), docs.clone(), profile);
        board.unwrap().with_peer(peer)
    };
    let never = |_: &Value| panic!("the other board reads it");
    work(seat, &twin(), &never);
    docs.write("ferry", MONDAY);
    let lab = board(seat, &docs);
    // The first has pinned the text, and the second waits for what it makes of it.
    as_own(seat, &lab, &support::owner(), At(10), &|_| panic!("asked"));
    let second = twin();
    work(seat, &second, &never);
    let wake = block(second.wake_at(&support::owner(), At(10))).unwrap();
    assert!(wake.is_some_and(|at| at.0 <= 5_010));
    let fact = json!([{"quote":MONDAY,"replaces":null}]);
    assert_eq!(work(seat, &lab, &|_| grasped(fact.clone())).len(), 1);
    work(seat, &second, &never);
    let twins = Reader::new(
        space("twin", Reality::Real, Protocol::Observe),
        support::owner(),
        Arc::new(seat.clone()),
    );
    let pinned = block(twins.pinned()).unwrap();
    let (_, grasp) = pinned[0].grasp.as_ref().unwrap();
    assert_eq!(grasp.facts[0].quote, MONDAY);
    // Each board still forgets by itself.
    place.withdraw("external/ferry/lab/1");
    assert_eq!(block(twins.pinned()).unwrap().len(), 1);
}

#[test]
fn a_board_that_nobody_runs_any_more_holds_up_no_other() {
    let (place, docs) = place();
    let seat = &place.1;
    block(seat.start("space/twin")).unwrap();
    let twin = space("twin", Reality::Real, Protocol::Observe);
    let arc: Arc<dyn Commit> = Arc::new(seat.clone());
    let garden = Arc::new(Garden(AtomicU64::new(0)));
    let owner = support::owner();
    let watch = Observer::new(twin.clone(), owner.clone(), arc.clone(), garden).unwrap();
    let peer = Reader::new(lab(), owner.clone(), arc.clone());
    let profile = CallProfile::new("value", "none");
    let twin = board::Board::new(twin, owner.clone(), arc, watch, docs.clone(), profile);
    let twin = twin.unwrap().with_peer(peer);
    let never = |_: &Value| panic!("the other board reads it");
    work(seat, &twin, &never);
    docs.write("ferry", MONDAY);
    // The window of the first closes right after it pinned the text.
    let lab = board(seat, &docs);
    as_own(seat, &lab, &owner, At(10), &|_| panic!("asked"));
    work(seat, &twin, &never);
    let fact = json!([{"quote":MONDAY,"replaces":null}]);
    let late = At(10 + 600_000);
    let asked = as_own(seat, &twin, &owner, late, &|_| grasped(fact.clone()));
    assert_eq!(asked, Some(1));
}

struct Until(Mutex<Option<At>>);
impl Allowance for Until {
    fn until(&self, _: At, _: usize) -> BoxFuture<'_, Result<Option<At>, WorkerError>> {
        let at = *self.0.lock().unwrap();
        Box::pin(async move { Ok(at) })
    }
}

#[test]
fn closing_the_window_leaves_only_what_always_runs_and_a_limit_binds_one_space() {
    let place = start(&["space/always", "space/open", "space/quiet"]);
    let seat = &place.1;
    let kernel = || {
        let mut kernel = Kernel::default();
        for (id, running) in [
            ("always", Some(Running::AlwaysOn)),
            ("open", Some(Running::WhenOpen)),
            // The core said nothing, and Clotho does not decide for it.
            ("quiet", None),
        ] {
            let mut of = space(id, Reality::Real, Protocol::BlindRound);
            if let Some(running) = running {
                of = of.with_running(running);
            }
            let room = room(seat, of.clone(), vec![matter("move")]);
            kernel.attach(of, true, support::owner(), room).unwrap();
        }
        kernel
    };
    let ids = |spaces: &mut dyn Iterator<Item = Attached>| {
        spaces
            .map(|one| one.space().id().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&mut kernel().running()), ["always", "open", "quiet"]);
    assert_eq!(ids(&mut kernel().unattended()), ["always"]);

    let limit = Arc::new(Until(Mutex::new(Some(At(NOON.0 + 500)))));
    let mut limited = kernel();
    limited.allow("always", limit.clone()).unwrap();
    assert!(limited.allow("nobody", limit.clone()).is_err());
    let all: Vec<_> = limited.running().collect();
    for one in &all {
        let asked = drive(seat, one, NOON, &reply).len();
        let wake = block(one.wake_at(one.owner(), NOON)).unwrap();
        if one.space().id() == "always" {
            // What costs nothing still goes on, and nothing counts as a try.
            assert_eq!((asked, wake), (0, Some(At(NOON.0 + 500))));
            assert_eq!(kinds(seat, "space/always"), ["space_made"]);
        } else {
            assert_eq!((asked, wake), (3, None));
        }
    }
    *limit.0.lock().unwrap() = None;
    assert_eq!(drive(seat, &all[0], NOON, &reply).len(), 3);
}

#[test]
fn each_member_has_its_own_model_and_the_pictures_it_may_see() {
    let place = start(&["space/advisory"]);
    let seat = &place.1;
    let picture = |name: &str| FileRef {
        sha256: format!("sha of {name}"),
        size: 9,
        mime: "image/png".into(),
        name: name.into(),
    };
    let mut question = matter("move");
    question.evidence[0].files = vec![picture("plan.png")];
    question.evidence[1].files = vec![picture("load.png")];
    let models = || {
        let of = |model: &str| CallProfile::new(model, "high");
        [("ada".to_owned(), of("one")), ("ben".to_owned(), of("two"))]
    };
    let desk = || room(seat, advisory(), vec![question.clone()]);
    let stranger = [("zoe".to_owned(), CallProfile::new("one", "low"))];
    assert!(desk().with_profiles(stranger.into()).is_err());
    let desk = desk().with_profiles(models().into()).unwrap();
    let sent = drive(seat, &desk, NOON, &reply);
    let seen: Vec<_> = sent
        .iter()
        .map(|run| {
            let files = run.files.iter().map(|file| file.name.as_str());
            (run.model.as_str(), files.collect::<Vec<_>>())
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("one", vec!["plan.png"]),
            ("two", vec!["load.png"]),
            ("scripted", vec!["plan.png", "load.png"])
        ]
    );
    assert!(sent[0].input.contains(r#""files":["plan.png"]"#));
    // The record names what was seen and holds no copy.
    let kept = format!("{:?}", rows(seat, "space/advisory"));
    assert!(!kept.contains("sha of"));
}

/// Every request of one kind begins with the same bytes, and in a talk each request of one
/// speaker goes on from what the last one began with.
#[test]
fn what_stays_the_same_comes_first_to_the_byte() {
    let common = |a: &str, b: &str| a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    let place = start(&["space/talk"]);
    let talk = space("talk", Reality::Real, Protocol::Turns { limit: 24 });
    let question = Matter {
        evidence: vec![evidence("contract", FEE, &[])],
        ..matter("move")
    };
    let voices = Told::with(
        &[("ada", "Reads the small print."), ("ben", "Counts first.")],
        true,
    );
    let talk = room(&place.1, talk, vec![question]).with_voices(voices);
    let turn = AtomicU64::new(0);
    let chat = |run: &Private| match run.label.as_str() {
        "space_turn" => {
            let n = turn.fetch_add(1, Ordering::SeqCst);
            json!({"say":format!("line {n}"),"evidence":["contract"],"done":false,
                "settles":[format!("settled {n}")],"opens":[],"closes":[]})
        }
        _ => reply(run),
    };
    let sent = drive(&place.1, &talk, NOON, &chat);
    let turns: Vec<_> = sent
        .iter()
        .filter(|run| run.label == "space_turn")
        .collect();
    assert_eq!(turns.len(), 24);
    for pair in turns.windows(3) {
        let (ada, ben, again) = (pair[0], pair[1], pair[2]);
        // The same person: every byte of the instructions.
        assert_eq!(ada.instructions, again.instructions);
        // Another person: rules, task and schema, up to who they are.
        let shared = common(&ada.instructions, &ben.instructions);
        assert!(ada.instructions[..shared].ends_with("\n\nYou are "));
    }
    let whole = |run: &Private| {
        run.input
            .split(r#"],"turns_left""#)
            .next()
            .unwrap()
            .to_owned()
    };
    let cuts = turns.windows(2).filter(|pair| {
        let evidence = pair[0].input.find(r#""turns""#).unwrap();
        assert!(
            common(&pair[0].input, &pair[1].input)
                >= evidence.min(pair[1].input.find(r#""so_far""#).unwrap_or(usize::MAX))
        );
        !whole(pair[1]).starts_with(&whole(pair[0]))
    });
    // The shape changes only when old turns are folded up.
    assert!(cuts.count() <= 2);
    let longest = turns.iter().map(|run| run.input.len()).max().unwrap();
    let last: Value = serde_json::from_str(&turns[23].input).unwrap();
    assert!(last["turns"].as_array().unwrap().len() < 16);
    assert_eq!(last["so_far"]["settled"].as_array().unwrap().len(), 8);
    assert!(longest < 4_000, "{longest}");
}

#[test]
fn two_lives_run_side_by_side_and_share_nothing() {
    let place = start(&["world", "space/harbor", "space/orchard"]);
    let seat = &place.1;
    let turns = Protocol::Turns { limit: 20 };
    let living = |id: &str| {
        let mut setting = life::setting();
        let owner = support::owner();
        let stream = format!("@space:{id}");
        setting.owner = Owner::new(owner.product(), owner.person(), &stream).unwrap();
        let of = space(id, Reality::Fiction, turns);
        let living = Living::in_space(&of, setting.clone(), Arc::new(seat.clone())).unwrap();
        (of, setting.owner, living)
    };
    let answer = |_: &Private| json!({});
    let mut kernel = Kernel::default();
    for id in ["harbor", "orchard"] {
        let (of, owner, living) = living(id);
        kernel.attach(of, true, owner, living).unwrap();
    }
    kernel.switch("orchard", false).unwrap();
    let morning = At(life::at(0, 9, 0));
    let count = |id: &str| {
        let (_, owner, _) = living(id);
        let rows = block(seat.read(&format!("space/{id}"), &owner, 0, 1000)).unwrap();
        for row in &rows {
            let body: Value = serde_json::from_str(&row.proposal.body.0).unwrap();
            assert_eq!(
                (&body["space"], &body["reality"]),
                (&json!(id), &json!("fiction"))
            );
        }
        rows.len()
    };
    let on: Vec<_> = kernel.running().collect();
    assert_eq!(on.len(), 1);
    // Nobody gives a usable answer, so every step passes as a plain one.
    let pass = |worker: &dyn Worker, owner: &Owner| {
        while let Some(todo) = block(worker.next(owner, morning)).unwrap() {
            let step = support::step(&todo).clone();
            let claimed = block(seat.claim(step.clone(), morning, 10, 3)).unwrap();
            let Claimed::Yours(claim) = claimed else {
                panic!("no claim")
            };
            let rows = match todo {
                Todo::Ready(_, rows) => rows,
                Todo::Ask(..) => worker.give_up(&step),
            };
            block(seat.commit(claim, rows)).unwrap();
        }
    };
    let _ = answer;
    pass(&on[0], on[0].owner());
    let harbor = count("harbor");
    assert!(harbor > 0);
    assert_eq!((count("orchard"), rows(seat, "world").len()), (0, 0));
    let (_, owner, orchard) = living("orchard");
    pass(&orchard, &owner);
    assert!(count("orchard") > 0);
    assert_eq!(count("harbor"), harbor);
    // Either goes on from its own records after a restart.
    let (_, owner, again) = living("harbor");
    assert!(block(again.next(&owner, morning)).unwrap().is_none());

    let setting = || {
        let mut setting = life::setting();
        setting.owner = Owner::new("archive", "visitor", "@space:harbor").unwrap();
        setting
    };
    let seat: Arc<dyn Commit> = Arc::new(seat.clone());
    for wrong in [
        space("harbor", Reality::Real, turns),
        space("harbor", Reality::Hypothetical, turns),
        space(crate::life::VILLAGE, Reality::Fiction, turns),
    ] {
        assert!(Living::in_space(&wrong, setting(), seat.clone()).is_err());
    }
    assert!(Living::new(setting(), seat).is_err());
}
