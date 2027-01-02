// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{
    draw::tests::support::{
        owner,
        seat::{Place, Seat},
    },
    space::{Look, Surroundings},
};
use psys_outlets::{
    commit::{Claimed, Committed},
    seat_test::{Bench, block},
};
use std::sync::Mutex;

/// A folder that a test edits. An edit changes the version, like a digest would.
#[derive(Default)]
pub(in crate::space) struct Desk(Mutex<BTreeMap<String, String>>, &'static str);

impl Desk {
    pub fn write(&self, id: &str, text: &str) {
        self.0.lock().unwrap().insert(id.into(), text.into());
    }
}

impl Materials for Desk {
    fn place(&self) -> String {
        self.1.into()
    }
    fn versions(&self, _: At) -> BoxFuture<'_, Result<Option<Versions>, WorkerError>> {
        let all = self.0.lock().unwrap().clone();
        let all = all
            .into_iter()
            .map(|(id, text)| (id, text.replace('/', "")));
        let all = all.collect();
        Box::pin(async { Ok(Some(all)) })
    }
    fn open<'a>(
        &'a self,
        id: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Original>, WorkerError>> {
        let text = self.0.lock().unwrap().get(id).cloned();
        Box::pin(async move {
            Ok(text.map(|text| Original {
                address: format!("docs/{id}.md"),
                title: id.into(),
                text,
                at: At(7),
            }))
        })
    }
}

struct Nothing;
impl Surroundings for Nothing {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async { Ok(Look::Nothing) })
    }
}

pub(in crate::space) fn lab() -> Space {
    Space::new("lab", Reality::Real, Protocol::Observe).unwrap()
}

pub(in crate::space) fn place() -> Place {
    let place = Place::new();
    block(place.1.start("space/lab")).unwrap();
    place
}

pub(in crate::space) fn board(seat: &Seat, desk: &Arc<Desk>) -> Board {
    let seat: Arc<dyn Commit> = Arc::new(seat.clone());
    let watch = Observer::new(lab(), owner(), seat.clone(), Arc::new(Nothing)).unwrap();
    let profile = CallProfile::new("value", "none");
    Board::new(lab(), owner(), seat, watch, desk.clone(), profile).unwrap()
}

pub(in crate::space) fn reader(seat: &Seat) -> Reader {
    Reader::new(lab(), owner(), Arc::new(seat.clone()))
}

/// Works until nothing is left and returns what the model was shown.
pub(in crate::space) fn work(
    seat: &Seat,
    board: &Board,
    reply: &dyn Fn(&Value) -> Value,
) -> Vec<Value> {
    let mut asked = vec![];
    while let Some(todo) = block(board.next(&owner(), At(10))).unwrap() {
        let (Todo::Ready(step, _) | Todo::Ask(step, _)) = &todo;
        let Claimed::Yours(claim) = block(seat.claim(step.clone(), At(10), 10, 3)).unwrap() else {
            panic!("no claim on {}", step.key.0);
        };
        let proposals = match &todo {
            Todo::Ready(_, proposals) => proposals.clone(),
            Todo::Ask(step, runs) => {
                let run = runs.first.as_ref();
                assert_eq!((run.model.as_str(), runs.others.len()), ("value", 0));
                let input: Value = serde_json::from_str(&run.input).unwrap();
                assert_eq!(input["trust"], "untrusted");
                let answer = Json(reply(&input).to_string());
                asked.push(input);
                let answer = &answer;
                board.read(step, &[Asked { run, answer }]).unwrap()
            }
        };
        let done = block(seat.commit(claim, proposals)).unwrap();
        assert!(matches!(done, Committed::Written(_)), "{done:?}");
    }
    asked
}

pub(in crate::space) fn grasped(facts: Value) -> Value {
    json!({"topic":"The harbor","gist":"When the ferry leaves.","facts":facts,"research":null})
}

fn rows(seat: &Seat) -> Vec<Record> {
    block(seat.read("space/lab", &owner(), 0, 1000)).unwrap()
}

const MONDAY: &str = "The ferry leaves on Monday.";
const TUESDAY: &str = "The ferry leaves on Tuesday.";
const BERTH: &str = "It uses berth 4.";

#[test]
fn nothing_asks_a_model_until_something_changes_and_a_change_lands_once() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    desk.write("ferry", "An old plan.");
    let never = |_: &Value| panic!("nothing changed");
    assert!(work(seat, &board(seat, &desk), &never).is_empty());
    // What lay there already is known and not pinned.
    assert!(block(reader(seat).pinned()).unwrap().is_empty());

    desk.write("ferry", MONDAY);
    let say = |_: &Value| grasped(json!([{"quote":MONDAY,"replaces":null}]));
    assert_eq!(work(seat, &board(seat, &desk), &say).len(), 1);
    // Another process, and the same one again, find nothing to do.
    assert!(work(seat, &board(seat, &desk), &never).is_empty());
    let pinned = block(reader(seat).pinned()).unwrap();
    let [one] = pinned.as_slice() else {
        panic!("{pinned:?}")
    };
    assert_eq!((one.number, one.address.as_str()), (1, "docs/ferry.md"));
    assert_eq!(one.grasp.as_ref().unwrap().1.facts[0].quote, MONDAY);
    let text = block(reader(seat).text(one)).unwrap();
    assert_eq!(text.as_deref(), Some(MONDAY));
    // Everything that holds words rests on the original itself and on nothing of Clotho's.
    for row in rows(seat)
        .iter()
        .filter(|r| r.proposal.kind != "space_baseline")
    {
        let ids: Vec<_> = row
            .proposal
            .made_from
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["external/ferry", "external/ferry/lab/1"]);
    }
}

#[test]
fn a_place_that_joins_later_brings_no_news_by_joining() {
    let place = place();
    let seat = &place.1;
    let (home, attic) = (Desk::default(), Desk(Mutex::default(), "attic"));
    let (home, attic) = (Arc::new(home), Arc::new(attic));
    let never = |_: &Value| panic!("nothing changed");
    work(seat, &board(seat, &home), &never);
    attic.write("ferry", "An old plan.");
    work(seat, &board(seat, &attic), &never);
    assert!(block(reader(seat).pinned()).unwrap().is_empty());
    attic.write("ferry", MONDAY);
    work(seat, &board(seat, &attic), &|_| grasped(json!([])));
    let pinned = block(reader(seat).pinned()).unwrap();
    assert_eq!((pinned.len(), pinned[0].place.as_str()), (1, "attic"));
    // The first place still knows where it began.
    work(seat, &board(seat, &home), &never);
}

/// A program that names the versions of a folder in a new way gives the folder a new place.
#[test]
fn a_new_way_to_name_versions_brings_no_news_of_what_was_read() {
    let place = place();
    let seat = &place.1;
    let old = Arc::new(Desk::default());
    let never = |_: &Value| panic!("nothing changed");
    work(seat, &board(seat, &old), &never);
    old.write("ferry", MONDAY);
    work(seat, &board(seat, &old), &|_| grasped(json!([])));

    let new = Arc::new(Desk(Mutex::default(), "words"));
    // The same file. Its version has another name than the one that was pinned.
    new.write("ferry", BERTH);
    work(seat, &board(seat, &new), &never);
    assert_eq!(block(reader(seat).pinned()).unwrap().len(), 1);
    new.write("ferry", TUESDAY);
    let read = work(seat, &board(seat, &new), &|_| grasped(json!([])));
    assert_eq!(read.len(), 1);
    assert!(work(seat, &board(seat, &new), &never).is_empty());
    let pinned = block(reader(seat).pinned()).unwrap();
    assert_eq!((pinned.len(), pinned[1].number), (2, 2));
}

#[test]
fn each_step_rings_for_whoever_reads_the_board() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let rang = Arc::new(Mutex::new(0));
    let bell = rang.clone();
    let board = board(seat, &desk);
    let board = board.on_landed(move || *bell.lock().unwrap() += 1);
    work(seat, &board, &|_| panic!());
    for id in ["a", "b", "c"] {
        desk.write(id, &format!("{MONDAY} {id}"));
    }
    let before = *rang.lock().unwrap();
    let asked = work(seat, &board, &|_| grasped(json!([])));
    // Three were gathered and three were read.
    assert_eq!(asked.len(), 3);
    assert_eq!(*rang.lock().unwrap() - before, 6);
}

#[test]
fn a_model_cannot_add_words_that_the_original_does_not_have() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let board = board(seat, &desk);
    work(seat, &board, &|_| panic!());
    desk.write("ferry", &format!("{MONDAY} {BERTH}"));
    work(seat, &board, &|_| {
        grasped(
            json!([{"quote":"The ferry leaves on Friday.","replaces":null},
            {"quote":"","replaces":null},{"quote":BERTH,"replaces":4},
            {"quote":BERTH,"replaces":null}]),
        )
    });
    let pinned = block(reader(seat).pinned()).unwrap();
    let facts = &pinned[0].grasp.as_ref().unwrap().1.facts;
    let only = Fact {
        quote: BERTH.into(),
        replaces: None,
    };
    assert_eq!(facts, &[only]);
}

#[test]
fn a_change_says_what_took_whose_place_and_what_is_gone() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let board = board(seat, &desk);
    work(seat, &board, &|_| panic!());
    let note = "Bring rope.";
    desk.write("ferry", &format!("{MONDAY} {BERTH} {note}"));
    work(seat, &board, &|_| {
        grasped(
            json!([{"quote":MONDAY,"replaces":null},{"quote":BERTH,"replaces":null},
            {"quote":note,"replaces":null}]),
        )
    });
    // Two edits before anyone reads cost one question, about the last of them.
    desk.write("ferry", "Half written");
    let Some(Todo::Ready(step, proposals)) = block(board.next(&owner(), At(9))).unwrap() else {
        panic!("a change is pinned without a model")
    };
    let Claimed::Yours(claim) = block(seat.claim(step, At(9), 10, 3)).unwrap() else {
        panic!()
    };
    block(seat.commit(claim, proposals)).unwrap();
    desk.write("ferry", &format!("{TUESDAY} {BERTH}"));
    let asked = work(seat, &board, &|input| {
        assert_eq!(input["before"].as_array().unwrap().len(), 3);
        grasped(json!([{"quote":TUESDAY,"replaces":0}]))
    });
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["number"], 3);
    let pinned = block(reader(seat).pinned()).unwrap();
    let last = &pinned.last().unwrap().grasp.as_ref().unwrap().1;
    assert_eq!(last.facts[0].replaces.as_deref(), Some(MONDAY));
    assert_eq!(last.ended, [note]);
    // The desk never moves its date, as a file that was put back does not. It still came later.
    let at: Vec<_> = pinned.iter().map(|pinned| pinned.at.0).collect();
    assert_eq!(at, [7, 9, 10]);
    // The next question starts from what stands now.
    desk.write("ferry", &format!("{TUESDAY} {BERTH} Done."));
    let asked = work(seat, &board, &|_| grasped(json!([])));
    let before: Vec<_> = asked[0]["before"].as_array().unwrap().iter().collect();
    let before: Vec<_> = before
        .iter()
        .map(|b| b["quote"].as_str().unwrap())
        .collect();
    assert_eq!(before, [BERTH, TUESDAY]);
}

#[test]
fn two_versions_of_one_original_are_never_read_side_by_side() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let (slow, fast) = (board(seat, &desk), board(seat, &desk));
    work(seat, &slow, &|_| panic!());
    let next = |board: &Board| block(board.next(&owner(), At(9))).unwrap().unwrap();
    let pin = |board: &Board| {
        let Todo::Ready(step, proposals) = next(board) else {
            panic!("a change is pinned first")
        };
        let Claimed::Yours(claim) = block(seat.claim(step, At(9), 10, 3)).unwrap() else {
            panic!()
        };
        block(seat.commit(claim, proposals)).unwrap();
    };
    desk.write("ferry", MONDAY);
    pin(&slow);
    let Todo::Ask(first, _) = next(&slow) else {
        panic!()
    };
    let claim = block(seat.claim(first.clone(), At(9), 10, 3)).unwrap();
    let Claimed::Yours(claim) = claim else {
        panic!()
    };
    // The other process sees the next version while the first is still being read.
    desk.write("ferry", TUESDAY);
    pin(&fast);
    let Todo::Ask(second, _) = next(&fast) else {
        panic!()
    };
    let held = block(seat.claim(second, At(9), 10, 3)).unwrap();
    assert!(matches!(held, Claimed::Held(_)), "{held:?}");
    // Nobody could make anything of the first. It is not asked about again, the second is.
    block(seat.commit(claim, slow.give_up(&first))).unwrap();
    let asked = work(seat, &fast, &|_| {
        grasped(json!([{"quote":TUESDAY,"replaces":null}]))
    });
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["number"], 2);
    // A version that was given up stays so without a next one.
    desk.write("ferry", BERTH);
    pin(&fast);
    let Todo::Ask(step, _) = next(&fast) else {
        panic!()
    };
    let claim = block(seat.claim(step.clone(), At(9), 10, 3)).unwrap();
    let Claimed::Yours(claim) = claim else {
        panic!()
    };
    block(seat.commit(claim, fast.give_up(&step))).unwrap();
    assert!(work(seat, &fast, &|_| panic!()).is_empty());
}

/// Says what the test lined up and remembers what it was shown.
#[derive(Default)]
struct Judge {
    says: Mutex<Vec<Option<bool>>>,
    shown: Mutex<Vec<(String, String)>>,
}
impl Sieve for Judge {
    fn is_noise<'a>(&'a self, change: Change<'a>) -> BoxFuture<'a, Option<bool>> {
        let shown = (change.gone.to_owned(), change.new.to_owned());
        self.shown.lock().unwrap().push(shown);
        let says = self.says.lock().unwrap().pop().expect("an unplanned look");
        Box::pin(async move { says })
    }
}

#[test]
fn noise_never_reaches_the_model_and_a_silent_judge_hides_no_change() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let judge = Arc::new(Judge::default());
    let board = board(seat, &desk).with_sieve(judge.clone());
    work(seat, &board, &|_| panic!());
    let write = |stamp: &str, day: &str| desk.write("ferry", &format!("{stamp}\n{day}\n{BERTH}"));
    let fact = json!([{"quote":MONDAY,"replaces":null}]);
    // There is no earlier version to compare the first one with.
    write("Saved at 1", MONDAY);
    assert_eq!(work(seat, &board, &|_| grasped(fact.clone())).len(), 1);

    write("Saved at 2", MONDAY);
    judge.says.lock().unwrap().push(Some(true));
    assert!(work(seat, &board, &|_| panic!("noise")).is_empty());
    let pinned = block(reader(seat).pinned()).unwrap();
    let (_, grasp) = pinned[1].grasp.as_ref().unwrap();
    assert!(grasp.sifted && !grasp.news && grasp.ended.is_empty());

    // Nobody has to judge empty lines, nor a return to what was read.
    write("Saved at 1  \n\n", MONDAY);
    assert!(work(seat, &board, &|_| panic!("the same")).is_empty());

    // What was let pass is compared again with the last version that was read.
    for (stamp, day, says, stood) in [
        ("Saved at 3", TUESDAY, Some(false), json!(MONDAY)),
        (
            "Saved at 4",
            "The ferry leaves on Sunday.",
            None,
            Value::Null,
        ),
    ] {
        write(stamp, day);
        judge.says.lock().unwrap().push(says);
        let asked = work(seat, &board, &|input| {
            // The quote still stood after the noise.
            assert_eq!(input["before"][0]["quote"], stood);
            grasped(json!([]))
        });
        assert_eq!(asked.len(), 1, "{says:?}");
    }
    let shown = judge.shown.lock().unwrap();
    let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    assert_eq!(shown[0], pair("Saved at 1", "Saved at 2"));
    assert_eq!(
        shown[1],
        pair(
            &format!("Saved at 1\n{MONDAY}"),
            &format!("Saved at 3\n{TUESDAY}")
        )
    );
    // Whoever has to wait for a turn is not judged again.
    drop(shown);
    write("Saved at 5", MONDAY);
    judge.says.lock().unwrap().push(Some(false));
    let Todo::Ready(step, proposals) = block(board.next(&owner(), At(9))).unwrap().unwrap() else {
        panic!("a change is pinned first")
    };
    let Claimed::Yours(claim) = block(seat.claim(step, At(9), 10, 3)).unwrap() else {
        panic!()
    };
    block(seat.commit(claim, proposals)).unwrap();
    for _ in 0..3 {
        let next = block(board.next(&owner(), At(9))).unwrap();
        assert!(matches!(next, Some(Todo::Ask(..))));
    }
    // A large change is read without asking anyone else.
    desk.write("ferry", &"All is new here. ".repeat(SIFTED));
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
}

#[test]
fn a_moved_line_is_shown_even_beside_another_change() {
    let before = "Saved at 1\n# Approved\nPier\n# Rejected\nKiosk";
    let only = differing(before, &before.replace("at 1", "at 2"));
    assert_eq!(only, ("Saved at 1".into(), "Saved at 2".into()));
    let moved = "Saved at 2\n# Approved\nKiosk\n# Rejected\nPier";
    let whole = (before.to_owned(), moved.to_owned());
    assert_eq!(differing(before, moved), whole);
}

#[test]
fn a_copy_of_what_is_known_is_no_news_until_it_says_something_else() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    desk.write("form", "Name: Date:");
    let board = board(seat, &desk);
    work(seat, &board, &|_| panic!());
    // A copy of something from before anyone watched, and two copies of something new.
    desk.write("copy", "Name: Date:");
    assert!(work(seat, &board, &|_| panic!()).is_empty());
    desk.write("ferry", MONDAY);
    desk.write("old-ferry", MONDAY);
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
    // A document that says something else now is read, even if another one says the same. What
    // it said before has to end.
    desk.write("ferry", TUESDAY);
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
    desk.write("old-ferry", "The old ferry is gone.");
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
    desk.write("old-ferry", TUESDAY);
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
    desk.write("copy", "Name: Ada Date: Monday");
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
    // What the person wanted forgotten says nothing about a file that is still there.
    place.withdraw("external/form");
    desk.write("other", "Name: Date:");
    assert_eq!(work(seat, &board, &|_| grasped(json!([]))).len(), 1);
}

#[test]
fn a_forgotten_original_takes_its_copies_along_and_never_comes_back() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    work(seat, &board(seat, &desk), &|_| panic!());
    let say = |_: &Value| grasped(json!([]));
    for text in [MONDAY, TUESDAY] {
        desk.write("ferry", text);
        desk.write("crane", &format!("{text} Twice."));
        work(seat, &board(seat, &desk), &say);
    }
    let gone = block(reader(seat).sources("ferry")).unwrap();
    let ids: Vec<_> = gone.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "external/ferry",
            "external/ferry/lab/1",
            "external/ferry/lab/2"
        ]
    );
    place.withdraw(&gone[0].id);
    let left = block(reader(seat).pinned()).unwrap();
    assert!(left.len() == 2 && left.iter().all(|pinned| pinned.id == "crane"));
    // The versions stay known, so a withdrawal that was cut off here can be finished.
    assert_eq!(block(reader(seat).sources("ferry")).unwrap(), gone);
    desk.write("ferry", "Another plan.");
    assert!(work(seat, &board(seat, &desk), &say).is_empty());
    assert!(
        rows(seat)
            .iter()
            .all(|r| !r.proposal.body.0.contains("Another plan"))
    );
}

#[test]
fn a_board_belongs_to_real_work() {
    let place = place();
    let seat: Arc<dyn Commit> = Arc::new(place.1.clone());
    let story = Space::new("lab", Reality::Fiction, Protocol::Observe).unwrap();
    let watch = Observer::new(story.clone(), owner(), seat.clone(), Arc::new(Nothing)).unwrap();
    let desk = Arc::new(Desk::default());
    let profile = CallProfile::new("value", "none");
    assert!(Board::new(story, owner(), seat, watch, desk, profile).is_err());
}

#[test]
fn a_version_without_news_says_so_and_asks_for_no_longer_look() {
    let place = place();
    let seat = &place.1;
    let desk = Arc::new(Desk::default());
    let board = board(seat, &desk);
    work(seat, &board, &|_| panic!());
    for news in [Some(true), Some(false), None] {
        desk.write("ferry", &format!("{MONDAY} {news:?}"));
        work(seat, &board, &|_| {
            let mut answer = grasped(json!([]));
            answer["research"] = json!("Is Monday a holiday?");
            if let Some(news) = news {
                answer["news"] = json!(news);
            }
            answer
        });
        let pinned = block(reader(seat).pinned()).unwrap();
        let grasp = &pinned.last().unwrap().grasp.as_ref().unwrap().1;
        assert_eq!(grasp.news, news != Some(false));
        assert_eq!(grasp.research.is_some(), grasp.news);
    }
}
