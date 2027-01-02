// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    super::board::tests::{Desk, board, grasped, lab, place, reader, work},
    *,
};
use crate::draw::tests::support::{owner, seat::Seat};
use psys_outlets::{
    BoxFuture,
    seat_test::{Bench, block},
};
use std::{collections::VecDeque, sync::Mutex};

/// A provider that answers what the test lined up and remembers what it was asked.
#[derive(Default)]
struct Slow {
    submits: Mutex<VecDeque<Result<Ticket, DelayedError>>>,
    looks: Mutex<VecDeque<Result<Progress, DelayedError>>>,
    handed: Mutex<Vec<DelayedWork>>,
    forgotten: Mutex<Vec<String>>,
    /// Other work of the host goes first.
    full: std::sync::atomic::AtomicBool,
}

impl Delayed for Slow {
    fn room<'a>(&'a self, _: &'a Cancel) -> BoxFuture<'a, Option<Box<dyn Send + Sync + 'a>>> {
        let full = self.full.load(std::sync::atomic::Ordering::Relaxed);
        Box::pin(async move { (!full).then(|| Box::new(()) as _) })
    }
    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
        self.handed.lock().unwrap().push(work.clone());
        let next = self.submits.lock().unwrap().pop_front();
        Box::pin(async { next.expect("an unplanned hand-in") })
    }
    fn look<'a>(
        &'a self,
        _: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        let next = self.looks.lock().unwrap().pop_front();
        Box::pin(async { next.expect("an unplanned look") })
    }
    fn cancel<'a>(
        &'a self,
        _: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        unreachable!()
    }
    fn forget<'a>(
        &'a self,
        ticket: &'a Ticket,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<(), DelayedError>> {
        self.forgotten.lock().unwrap().push(ticket.0.clone());
        Box::pin(async { Ok(()) })
    }
}

const DAY: u64 = 24 * HOUR;
const QUESTION: &str = "Is berth 4 deep enough?";

fn open_question(seat: &Seat, desk: &Arc<Desk>, id: &str) {
    desk.write(id, &format!("{id} uses berth 4."));
    work(seat, &board(seat, desk), &|_| {
        let mut answer = grasped(json!([]));
        answer["research"] = json!(QUESTION);
        answer
    });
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

fn go(research: &Research, now: u64) -> Option<u64> {
    let next = block(research.advance(At(now), &Cancel::default()));
    next.unwrap().map(|at| at.0)
}

fn ticket(name: &str) -> Result<Ticket, DelayedError> {
    Ok(Ticket(name.into()))
}

#[test]
fn a_question_waits_for_hours_and_its_answer_lies_beside_the_original() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    slow.submits.lock().unwrap().push_back(ticket("t1"));
    let start = 1_000_000;
    let next = go(&research(seat, &slow), start).unwrap();
    assert!(next > start);
    let handed = slow.handed.lock().unwrap()[0].clone();
    assert_eq!(handed.model, "deep");
    assert!(handed.input.contains(QUESTION) && handed.input.contains("ferry uses berth 4."));

    // The batch is late. Meanwhile the board goes on.
    slow.looks.lock().unwrap().push_back(Ok(Progress::Queued));
    go(&research(seat, &slow), next);
    desk.write("crane", "The crane is new.");
    assert_eq!(
        work(seat, &board(seat, &desk), &|_| grasped(json!([]))).len(),
        1
    );

    let done = Progress::Done {
        text: "Deep enough at high water.".into(),
        usage: Default::default(),
    };
    slow.looks.lock().unwrap().push_back(Ok(done));
    // Another process goes on with the same ticket.
    assert_eq!(go(&research(seat, &slow), next + HOUR), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    assert_eq!(go(&research(seat, &slow), next + 2 * HOUR), None);
    let pinned = block(reader(seat).pinned()).unwrap();
    let answer = pinned[0].answer.as_ref().unwrap();
    assert_eq!(answer.1, "Deep enough at high water.");
}

#[test]
fn a_hand_in_that_may_have_arrived_is_never_repeated() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    let lost = Err(DelayedError::Unknown);
    slow.submits.lock().unwrap().push_back(lost);
    for now in [1, HOUR, 2 * DAY] {
        go(&research(seat, &slow), now);
    }
    assert_eq!(slow.handed.lock().unwrap().len(), 1);

    // The process died between the hand-in and the ticket.
    open_question(seat, &desk, "crane");
    let cut = research(seat, &slow);
    let place = ("crane".to_owned(), 1, 1);
    let begun = cut.write(&place, "begun", json!({}), vec![], vec![], At(3 * DAY));
    assert!(block(begun).unwrap() == Noted::Now);
    for now in [3 * DAY + 1, 3 * DAY + HOUR, 9 * DAY] {
        go(&research(seat, &slow), now);
    }
    assert_eq!(slow.handed.lock().unwrap().len(), 1);
}

#[test]
fn a_busy_provider_is_asked_again_and_no_day_has_a_limit() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    let busy = Err(DelayedError::Later {
        after_ms: Some(500),
    });
    slow.submits.lock().unwrap().extend([busy, ticket("t1")]);
    assert_eq!(go(&research(seat, &slow), 1_000), Some(1_500));
    assert_eq!(go(&research(seat, &slow), 1_400), Some(1_500));
    go(&research(seat, &slow), 1_500);
    assert_eq!(slow.handed.lock().unwrap().len(), 2);
    // Many more on the same day are all handed in.
    let ids: Vec<_> = (0..20).map(|n| format!("crane{n}")).collect();
    for id in &ids {
        open_question(seat, &desk, id);
        slow.submits.lock().unwrap().push_back(ticket(id));
    }
    slow.looks.lock().unwrap().push_back(Ok(Progress::Queued));
    go(&research(seat, &slow), 2_000);
    assert_eq!(slow.handed.lock().unwrap().len(), 22);
}

#[test]
fn waiting_for_a_place_is_no_attempt_however_long_it_lasts() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    let looked = || {
        let owner = owner();
        let rows = psys_outlets::commit::RecordReader::read(seat, "space/lab", &owner, 0, 100);
        let rows = block(rows).unwrap().into_iter();
        rows.filter(|row| row.proposal.kind == "space_research")
            .count()
    };
    slow.full.store(true, std::sync::atomic::Ordering::Relaxed);
    for now in 1..100 {
        assert!(go(&research(seat, &slow), now * HOUR).is_some());
    }
    assert_eq!((looked(), slow.handed.lock().unwrap().len()), (0, 0));
    // The host holds it back at the last moment, or the person closes the program. Both are
    // written down, and neither left.
    slow.full.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut now = 100 * HOUR;
    for n in 0..20 {
        let kept = [DelayedError::Held, DelayedError::Cancelled][n % 2].clone();
        slow.submits.lock().unwrap().push_back(Err(kept));
        go(&research(seat, &slow), now);
        now += HOUR;
    }
    // Only what the provider turned down counts.
    for _ in 0..TRIES {
        let busy = Err(DelayedError::Later { after_ms: None });
        slow.submits.lock().unwrap().push_back(busy);
        go(&research(seat, &slow), now);
        now += 2 * HOUR;
    }
    assert_eq!(slow.handed.lock().unwrap().len(), 20 + TRIES);
    assert_eq!(go(&research(seat, &slow), now + DAY), None, "given up");
}

#[test]
fn forgetting_an_original_forgets_it_at_the_provider_too() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    slow.submits.lock().unwrap().push_back(ticket("t1"));
    go(&research(seat, &slow), 1_000);
    place.withdraw("external/ferry");
    // It is not even looked at.
    assert_eq!(go(&research(seat, &slow), 2_000), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    let rows = block(psys_outlets::commit::RecordReader::read(
        seat,
        "space/lab",
        &owner(),
        0,
        100,
    ));
    assert!(
        rows.unwrap()
            .iter()
            .all(|r| !r.proposal.body.0.contains("berth 4"))
    );
}

#[test]
fn a_provider_that_asks_for_time_gets_it_however_often_the_board_looks() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    slow.submits.lock().unwrap().push_back(ticket("t1"));
    let research = research(seat, &slow);
    let start = 1_000;
    go(&research, start);
    let busy = Err(DelayedError::Later {
        after_ms: Some(HOUR),
    });
    slow.looks.lock().unwrap().push_back(busy);
    let until = Some(start + HOUR);
    assert_eq!(go(&research, start), until);
    // A look that nobody lined up would panic.
    for now in [start + 1, start + HOUR / 2, start + HOUR - 1] {
        assert_eq!(go(&research, now), until);
    }
    slow.looks.lock().unwrap().push_back(Ok(Progress::Running));
    let next = go(&research, start + HOUR).unwrap();
    assert!(next > start + HOUR);
    // Nothing is to be gained by waiting once the original is withdrawn.
    place.withdraw("external/ferry");
    assert_eq!(go(&research, start + HOUR + 1), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
}

#[test]
fn the_provider_keeps_an_answer_until_its_record_stands() {
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    slow.submits.lock().unwrap().push_back(ticket("t1"));
    go(&research(seat, &slow), 1_000);
    // Another process claimed the record of the answer and was cut off there.
    let from = block(reader(seat).sources("ferry")).unwrap();
    let step = Step {
        engine: "space/lab".into(),
        owner: owner(),
        key: StepKey("research/ferry/1/1/answer".into()),
        basis: from,
        seen: None,
    };
    let held = block(seat.claim(step, At(2_000), HOLD, 3)).unwrap();
    assert!(matches!(held, Claimed::Yours(_)));
    let done = || {
        Ok(Progress::Done {
            text: "Deep enough.".into(),
            usage: Default::default(),
        })
    };
    slow.looks.lock().unwrap().extend([done(), done()]);
    let again = go(&research(seat, &slow), 3_000).unwrap();
    assert!(slow.forgotten.lock().unwrap().is_empty());
    assert_eq!(go(&research(seat, &slow), again), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    let pinned = block(reader(seat).pinned()).unwrap();
    assert_eq!(pinned[0].answer.as_ref().unwrap().1, "Deep enough.");
}

#[test]
fn a_space_that_rests_hands_in_nothing_new_and_still_takes_what_was_paid_for() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let place = place();
    let (seat, desk, slow) = (
        &place.1,
        Arc::new(Desk::default()),
        Arc::new(Slow::default()),
    );
    work(seat, &board(seat, &desk), &|_| panic!());
    open_question(seat, &desk, "ferry");
    slow.submits.lock().unwrap().push_back(ticket("t1"));
    let open = Arc::new(AtomicBool::new(true));
    let look = || {
        let open = open.clone();
        let stands = move || -> BoxFuture<'static, _> {
            let stands = open.load(Ordering::Relaxed);
            Box::pin(async move { Ok(stands) })
        };
        research(seat, &slow).with_standing(Arc::new(stands))
    };
    let next = go(&look(), 1_000_000).unwrap();
    open_question(seat, &desk, "crane");
    open.store(false, Ordering::Relaxed);
    let done = Progress::Done {
        text: "Deep enough.".into(),
        usage: Default::default(),
    };
    slow.looks.lock().unwrap().push_back(Ok(done));
    go(&look(), next + HOUR);
    assert_eq!(slow.handed.lock().unwrap().len(), 1);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    // It was started again.
    open.store(true, Ordering::Relaxed);
    slow.submits.lock().unwrap().push_back(ticket("t2"));
    go(&look(), next + 2 * HOUR);
    assert_eq!(slow.handed.lock().unwrap().len(), 2);
}
