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
}

impl Delayed for Slow {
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

const QUESTION: &str = "Is berth 4 deep enough?";

fn open_question(seat: &Seat, desk: &Arc<Desk>, id: &str) {
    desk.write(id, &format!("{id} uses berth 4."));
    work(seat, &board(seat, desk), &|_| {
        let mut answer = grasped(json!([]));
        answer["research"] = json!(QUESTION);
        answer
    });
}

fn research(seat: &Seat, provider: &Arc<Slow>, per_day: usize) -> Research {
    let plan = Plan {
        model: "deep".into(),
        effort: "high".into(),
        max_output: 100,
        per_day,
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
    let next = go(&research(seat, &slow, 3), start).unwrap();
    assert!(next > start);
    let handed = slow.handed.lock().unwrap()[0].clone();
    assert_eq!(handed.model, "deep");
    assert!(handed.input.contains(QUESTION) && handed.input.contains("ferry uses berth 4."));

    // The batch is late. Meanwhile the board goes on.
    slow.looks.lock().unwrap().push_back(Ok(Progress::Queued));
    go(&research(seat, &slow, 3), next);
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
    assert_eq!(go(&research(seat, &slow, 3), next + HOUR), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    assert_eq!(go(&research(seat, &slow, 3), next + 2 * HOUR), None);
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
        go(&research(seat, &slow, 3), now);
    }
    assert_eq!(slow.handed.lock().unwrap().len(), 1);

    // The process died between the hand-in and the ticket.
    open_question(seat, &desk, "crane");
    let cut = research(seat, &slow, 3);
    let place = ("crane".to_owned(), 1, 1);
    let begun = cut.write(&place, "begun", json!({}), vec![], vec![], At(3 * DAY));
    assert!(block(begun).unwrap() == Noted::Now);
    for now in [3 * DAY + 1, 3 * DAY + HOUR, 9 * DAY] {
        go(&research(seat, &slow, 3), now);
    }
    assert_eq!(slow.handed.lock().unwrap().len(), 1);
}

#[test]
fn a_busy_provider_is_asked_again_and_the_day_has_a_limit() {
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
    assert_eq!(go(&research(seat, &slow, 2), 1_000), Some(1_500));
    assert_eq!(go(&research(seat, &slow, 2), 1_400), Some(1_500));
    go(&research(seat, &slow, 2), 1_500);
    assert_eq!(slow.handed.lock().unwrap().len(), 2);
    // Two hand-ins are all that this day has.
    open_question(seat, &desk, "crane");
    slow.looks
        .lock()
        .unwrap()
        .extend([Ok(Progress::Queued), Ok(Progress::Queued)]);
    go(&research(seat, &slow, 2), 2_000);
    assert_eq!(slow.handed.lock().unwrap().len(), 2);
    slow.submits.lock().unwrap().push_back(ticket("t2"));
    go(&research(seat, &slow, 2), 2_000 + DAY);
    assert_eq!(slow.handed.lock().unwrap().len(), 3);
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
    go(&research(seat, &slow, 2), 1_000);
    place.withdraw("external/ferry");
    // It is not even looked at.
    assert_eq!(go(&research(seat, &slow, 2), 2_000), None);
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
    let research = research(seat, &slow, 2);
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
    go(&research(seat, &slow, 2), 1_000);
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
    let again = go(&research(seat, &slow, 2), 3_000).unwrap();
    assert!(slow.forgotten.lock().unwrap().is_empty());
    assert_eq!(go(&research(seat, &slow, 2), again), None);
    assert_eq!(*slow.forgotten.lock().unwrap(), ["t1"]);
    let pinned = block(reader(seat).pinned()).unwrap();
    assert_eq!(pinned[0].answer.as_ref().unwrap().1, "Deep enough.");
}
