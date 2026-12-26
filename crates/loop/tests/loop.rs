// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_loop::*;
use psyche_types::{Delivery, Kind, MessageId};

fn run() -> Run {
    Run::new(Limits {
        turns: 50,
        retries: 3,
        deaths: 5,
        all_deaths: 20,
    })
}
fn to_judge(kinds: Vec<Kind>) -> Run {
    let mut r = run();
    r.on(Event::Go);
    r.on(Event::Ready { attempt: 1 });
    r.on(Event::Called { attempt: 1, kinds });
    r
}
fn answered() -> Run {
    let mut r = to_judge(vec![Kind::Outward]);
    r.on(Event::Ask { id: 0, rev: 0 });
    r.on(Event::Yes { id: 0, rev: 0 });
    assert_eq!(r.state, State::Judging);
    r
}
#[test]
fn a_yes_that_no_longer_holds_is_not_stuck() {
    let mut r = answered();
    let d = r.on(Event::Ask { id: 0, rev: 0 });
    assert!(
        !d.is_empty(),
        "the gate asks again after a yes (rules or print changed) and nothing happens: {:?}",
        r.state
    );
    assert_eq!(r.acts[0].0.rev, 1);
    assert_eq!(r.acts[0].1, Mark::Waiting);
    assert!(r.on(Event::Yes { id: 0, rev: 0 }).is_empty());
    assert_eq!(
        r.on(Event::Yes { id: 0, rev: 1 }),
        [Do::Write, Do::Judge(r.acts[0].0)]
    );
}
#[test]
fn a_yes_with_an_open_unknown_is_not_stuck() {
    let mut r = answered();
    let d = r.on(Event::Unsure { id: 0, rev: 0 });
    assert!(
        !d.is_empty(),
        "unsure after a yes and nothing happens: {:?}",
        r.state
    );
    assert_eq!(d, [Do::Write, Do::CheckEarlier(r.acts[0].0)]);
    r.on(Event::Checked {
        id: 0,
        found: Found::CannotTell,
    });
    assert_eq!(r.acts[0].1, Mark::Waiting);
    assert!(r.on(Event::Yes { id: 0, rev: 0 }).is_empty());
}
#[test]
fn dying_while_stopping_ends() {
    let mut r = to_judge(vec![Kind::Outward]);
    r.on(Event::Allowed { id: 0, rev: 0 });
    assert_eq!(r.on(Event::Stop), [Do::Cut, Do::Write]);
    for _ in 0..500 {
        assert!(!r.on(Event::PowerOn).contains(&Do::TellStopped));
    }
    assert_eq!(r.state, State::Ended, "500 starts and still stopping");
    assert_eq!(r.why, Why::StillRunning);
    assert_eq!(r.acts[0].1, Mark::Unknown);
}
#[test]
fn new_words_end_the_old_model_call() {
    let mut r = run();
    r.on(Event::Go);
    r.on(Event::Ready { attempt: 1 });
    let d = r.on(Event::Said {
        id: MessageId(1),
        delivery: Delivery::Immediate,
    });
    assert!(d.contains(&Do::Cut), "the old call goes on: {d:?}");
}
#[test]
fn a_failed_side_talk_keeps_the_question() {
    let mut r = to_judge(vec![Kind::Outward]);
    r.on(Event::Ask { id: 0, rev: 0 });
    r.on(Event::Said {
        id: MessageId(1),
        delivery: Delivery::Immediate,
    });
    r.on(Event::Ready { attempt: 2 });
    let effects = r.on(Event::Failed {
        attempt: 2,
        error: ModelError::Fatal,
    });
    assert_eq!(
        r.acts[0].1,
        Mark::Waiting,
        "a question of two days ago is closed because the model failed on something else"
    );
    assert_eq!(r.state, State::Parked);
    assert!(effects.contains(&Do::ReportFailure { attempt: 2 }));
    assert_eq!(r.unread, [(MessageId(1), Delivery::Immediate)]);
    assert_eq!(r.on(Event::PowerOn), [Do::AskPerson(r.acts[0].0)]);
}
