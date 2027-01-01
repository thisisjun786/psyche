// SPDX-License-Identifier: AGPL-3.0-only
//! The harbour runs work of several steps on the shared step machine and keeps
//! the ledger in its own seat. The process dies for real in the third step.
use psys_harness::{
    Ask, Book, BookError, Ending, Envelope, Halt, Input, Method, Plan, Reports, Route, Slot, State,
    Step, Target,
};
use psys_outlets::commit::Commit;
use psys_runtime::drive::seat::FileSeat;
use psys_types::{At, Owner};
use std::{fs, path::Path, process::Command, sync::Arc};

const DYING: &str = "HARBOUR_DIES_IN";
const NOW: At = At(1_000);

fn owner() -> Owner {
    Owner::new("harbour", "keeper", "log").unwrap()
}

fn seat(dir: &Path) -> Arc<dyn Commit> {
    Arc::new(FileSeat::open(dir.join("seat")).unwrap())
}

/// Measure, draw, warn the boats, and only then write the log.
fn voyage(outward: bool) -> Plan {
    let mut warn = Step::new("warn", "Warn the boats")
        .needs(&["measure", "draw"])
        .gives(Slot::file("warning"));
    if outward {
        warn = warn
            .done_when("The boats answered the warning (receipt)")
            .outward();
    }
    let mut envelope = Envelope::new(
        Route::method(Method::Change, Some(Target::Record)),
        "Keep the boats off the sandbank",
    );
    envelope.scope = vec!["berths/north".into()];
    envelope.stop = vec!["the tide turns".into()];
    Plan {
        envelope,
        cards: vec![],
        steps: vec![
            Step::new("measure", "Measure the depth").gives(Slot::form("depths", &["berth", "cm"])),
            Step::new("draw", "Draw the map").gives(Slot::file("map")),
            warn,
            Step::new("log", "Write it in the log")
                .needs(&["warn"])
                .gives(Slot::file("entry")),
        ],
    }
}

fn now(dir: &Path) -> impl FnMut(&Input) -> Option<String> {
    let dir = dir.to_owned();
    move |input| Some(psys_harness::digest(&fs::read(dir.join(&input.name)).ok()?))
}

/// The worker writes a file and a line in `ran`. The harbour reads the file itself.
fn work(dir: &Path, plan: &Plan, id: &str) -> Reports {
    let step = plan.steps.iter().find(|step| step.id == id).unwrap();
    let ran = fs::read_to_string(dir.join("ran")).unwrap_or_default();
    fs::write(dir.join("ran"), format!("{ran}{id}\n")).unwrap();
    let slot = &step.gives[0];
    fs::write(dir.join(&slot.name), r#"{"berth": "north", "cm": 420}"#).unwrap();
    Reports {
        handed: vec![slot.inspect(&fs::read(dir.join(&slot.name)).unwrap())],
        ..Reports::default()
    }
}

async fn sail(dir: &Path, book: &mut Book, dies: Option<&str>) {
    while let Some(step) = book.ledger().ready().first().map(ToString::to_string) {
        let assignment = book.change(NOW, |ledger| ledger.start(&step, now(dir)));
        let attempt = assignment.await.unwrap().attempt;
        let plan = book.ledger().plan().clone();
        let reports = work(dir, &plan, &step);
        if dies == Some(step.as_str()) {
            std::process::abort();
        }
        book.change(NOW, |ledger| {
            ledger.end(&step, attempt, Ending::Done, reports)
        })
        .await
        .unwrap();
    }
}

/// Only the child process of the tests below gets past the first line.
#[tokio::test]
async fn a_harbour_that_dies() {
    let Ok(dir) = std::env::var(DYING) else {
        return;
    };
    let (dir, outward) = dir.split_once('|').unwrap();
    let dir = Path::new(dir);
    let plan = voyage(outward == "true");
    let mut book = Book::begin(seat(dir), owner(), "sandbank", plan, NOW)
        .await
        .unwrap();
    sail(dir, &mut book, Some("warn")).await;
}

fn die(dir: &Path, outward: bool) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_harbour_that_dies"])
        .env(DYING, format!("{}|{outward}", dir.display()))
        .output()
        .unwrap()
        .status;
    assert!(!status.success());
    let ran = fs::read_to_string(dir.join("ran")).unwrap();
    assert_eq!(ran, "measure\ndraw\nwarn\n", "it died in the third step");
}

#[tokio::test]
async fn work_goes_on_from_the_step_that_a_killed_process_was_in() {
    let dir = tempfile::tempdir().unwrap();
    die(dir.path(), false);
    let mut book = Book::begin(seat(dir.path()), owner(), "sandbank", voyage(false), NOW)
        .await
        .unwrap();
    assert_eq!(book.ledger().state("warn"), Some(State::Running));
    // Only the goal's own envelope is on file, and the next worker hears it.
    let read = Book::open(seat(dir.path()), owner(), "sandbank")
        .await
        .unwrap();
    assert_eq!(read.ledger().plan().envelope, voyage(false).envelope);
    let mut again = read.ledger().clone();
    again.recover().unwrap();
    let assignment = again.start("warn", now(dir.path())).unwrap();
    let ask = Ask::new(Route::method(Method::Change, None));
    let piece = again.slice(&assignment, ask).unwrap().envelope;
    assert_eq!(piece.goal, "Keep the boats off the sandbank");
    assert_eq!(piece.stop, ["the tide turns"]);
    assert_eq!(piece.scope, ["berths/north"]);
    book.change(NOW, |ledger| ledger.recover()).await.unwrap();
    sail(dir.path(), &mut book, None).await;
    let ran = fs::read_to_string(dir.path().join("ran")).unwrap();
    assert_eq!(ran, "measure\ndraw\nwarn\nwarn\nlog\n");
    assert!(book.ledger().standing().can_be_accepted());

    let other = Book::begin(seat(dir.path()), owner(), "sandbank", voyage(true), NOW).await;
    assert_eq!(other.err(), Some(BookError::OtherPlan));
}

#[tokio::test]
async fn a_warning_that_may_have_gone_out_is_looked_up_first() {
    let dir = tempfile::tempdir().unwrap();
    die(dir.path(), true);
    let mut book = Book::open(seat(dir.path()), owner(), "sandbank")
        .await
        .unwrap();
    book.change(NOW, |ledger| ledger.recover()).await.unwrap();
    assert_eq!(book.ledger().state("warn"), Some(State::OutcomeUnknown));
    sail(dir.path(), &mut book, None).await;
    let ran = || fs::read_to_string(dir.path().join("ran")).unwrap();
    assert_eq!(
        ran(),
        "measure\ndraw\nwarn\n",
        "nothing ran before the answer"
    );

    let plan = book.ledger().plan().clone();
    let warn = &plan.steps[2];
    let found = Reports {
        handed: vec![warn.gives[0].inspect(&fs::read(dir.path().join("warning")).unwrap())],
        findings: vec![warn.criteria[0].met("radio/7")],
        said: None,
    };
    book.change(NOW, |ledger| ledger.settle("warn", Some(found)))
        .await
        .unwrap();
    sail(dir.path(), &mut book, None).await;
    assert_eq!(ran(), "measure\ndraw\nwarn\nlog\n");
}

#[tokio::test]
async fn two_drivers_never_start_the_same_step() {
    let dir = tempfile::tempdir().unwrap();
    let shared = seat(dir.path());
    let begin = || Book::begin(shared.clone(), owner(), "sandbank", voyage(false), NOW);
    let (mut one, mut two) = (begin().await.unwrap(), begin().await.unwrap());
    let none = |_: &Input| None;
    one.change(NOW, |ledger| ledger.start("measure", none))
        .await
        .unwrap();
    let late = two
        .change(NOW, |ledger| ledger.start("measure", none))
        .await;
    assert_eq!(late, Err(BookError::Moved));
    assert_eq!(
        two.ledger().state("measure"),
        Some(State::Ready),
        "unchanged"
    );

    // Another work of the same owner has a ledger of its own.
    let other = Book::begin(shared.clone(), owner(), "sand", voyage(false), NOW).await;
    assert_eq!(other.unwrap().ledger().events().len(), 1);

    // Two events of one change are saved together, and the next driver sees both.
    let both = one.change(NOW, |ledger| {
        ledger.start("draw", none)?;
        Ok(ledger.stop())
    });
    both.await.unwrap();
    let works = Book::works(shared.as_ref(), &owner()).await.unwrap();
    assert_eq!(works, ["sandbank", "sand"]);
    let read = Book::open(shared, owner(), "sandbank").await.unwrap();
    let first = read.ledger().plan().steps[0].id.clone();
    assert_eq!(read.started(&first), Some(NOW));
    assert_eq!(read.started("none"), None);
    assert_eq!(read.ledger().events(), one.ledger().events());
    assert_eq!(read.ledger().halt(), Halt::Stopping);
}

#[tokio::test]
async fn a_goal_that_is_being_closed_takes_no_change() {
    let dir = tempfile::tempdir().unwrap();
    let seat = seat(dir.path());
    let plan = voyage(false);
    let book = Book::begin(seat.clone(), owner(), "voyage", plan, At(1));
    let book = book.await.unwrap();
    let step = book.ledger().ready()[0].to_owned();
    let other = || Book::open(seat.clone(), owner(), "voyage");
    let start = async |book: &mut Book| {
        let start = book.change(At(2), |ledger| ledger.start(&step, |_| None));
        start.await.map(drop)
    };

    // Whoever went on first wins, and the state that was looked at is old.
    let hold = book.hold(At(2)).await.unwrap();
    let mut late = other().await.unwrap();
    assert_eq!(start(&mut late).await, Err(BookError::Moved));
    hold.release().await.unwrap();
    start(&mut late).await.unwrap();
    assert!(matches!(book.hold(At(3)).await, Err(BookError::Moved)));

    // After the end, a driver that opened the book before changes nothing.
    late.hold(At(3)).await.unwrap().end().await.unwrap();
    let again = late.change(At(4), |ledger| Ok(ledger.stop()));
    assert_eq!(again.await.map(drop), Err(BookError::Moved));
    let read = other().await.unwrap();
    assert_eq!(read.ledger().events(), late.ledger().events());
}
