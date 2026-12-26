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
    assert_eq!(r.on(Event::Stop), [Do::Cut(1), Do::Write]);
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
    assert!(d.contains(&Do::Cut(1)), "the old call goes on: {d:?}");
}

#[test]
fn deferred_words_keep_the_model_running() {
    for delivery in [Delivery::Boundary, Delivery::FollowUp] {
        let mut r = run();
        r.on(Event::Go);
        r.on(Event::Ready { attempt: 1 });
        assert_eq!(
            r.on(Event::Said {
                id: MessageId(2),
                delivery
            }),
            [Do::Write]
        );
        assert_eq!(r.state, State::Thinking);
        assert_eq!(
            r.on(Event::Answered { attempt: 1 }),
            [Do::Write, Do::Prepare { attempt: 2 }]
        );
    }
}

#[test]
fn interrupted_read_keeps_the_revision_and_rechecks_the_original_decision() {
    for approved in [false, true] {
        let mut r = to_judge(vec![Kind::Read]);
        if approved {
            r.on(Event::Ask { id: 0, rev: 0 });
            r.on(Event::Yes { id: 0, rev: 0 });
        }
        r.on(Event::Allowed { id: 0, rev: 0 });
        let act = r.acts[0].0;
        assert_eq!(r.acts[0].1, Mark::Started(approved));
        for cut in 1..=2 {
            assert_eq!(r.on(Event::PowerOn), [Do::Write, Do::Cut(cut)]);
        }
        let before = r.clone();
        for sure in [false, true] {
            assert!(r.on(Event::Gone { cut: 1, sure }).is_empty());
            assert_eq!(r, before);
        }
        assert_eq!(
            r.on(Event::Gone { cut: 2, sure: true }),
            [Do::Write, Do::Judge(act)]
        );
        assert_eq!(
            r.acts[0],
            (
                act,
                if approved {
                    Mark::Answered
                } else {
                    Mark::Proposed
                }
            )
        );
        assert_eq!(
            r.on(Event::Allowed { id: 0, rev: 0 }),
            [Do::Write, Do::Run(act)]
        );
    }
}

#[test]
fn follow_up_during_retry_waits_for_an_earlier_boundary() {
    let mut r = run();
    r.on(Event::Go);
    r.on(Event::Ready { attempt: 1 });
    r.on(Event::Said {
        id: MessageId(1),
        delivery: Delivery::Boundary,
    });
    r.on(Event::Failed {
        attempt: 1,
        error: ModelError::Later,
    });
    r.on(Event::Said {
        id: MessageId(2),
        delivery: Delivery::FollowUp,
    });
    assert_eq!(r.reading, Some(MessageId(1)));
    r.on(Event::Ready { attempt: 2 });
    r.on(Event::Answered { attempt: 2 });
    assert_eq!(r.reading, Some(MessageId(2)));
}

#[test]
fn no_check_before_confirmed_termination() {
    let mut r = to_judge(vec![Kind::Outward]);
    r.on(Event::Allowed { id: 0, rev: 0 });
    r.on(Event::PowerOn);
    assert!(
        r.on(Event::Checked {
            id: 0,
            found: Found::Not
        })
        .is_empty()
    );
    assert_eq!(
        r.on(Event::Gone {
            cut: r.cuts,
            sure: true
        }),
        [Do::Write, Do::Check(r.acts[0].0)]
    );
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

#[test]
fn consent_to_risk_survives_recovery_but_never_overrides_a_veto() {
    let mut r = answered();
    assert!(!r.accepted_risk(r.acts[0].0));
    r.on(Event::Unsure { id: 0, rev: 0 });
    r.on(Event::Checked {
        id: 0,
        found: Found::CannotTell,
    });
    let act = r.acts[0].0;
    assert!(!r.accepted_risk(act));
    r.on(Event::Yes { id: 0, rev: 1 });
    r.on(Event::PowerOn);
    assert!(r.accepted_risk(act));
    assert_eq!(r.on(Event::Unsure { id: 0, rev: 1 }), [Do::Judge(act)]);
    let mut denied = r.clone();
    denied.on(Event::Denied { id: 0, rev: 1 });
    assert_eq!(denied.acts[0].1, Mark::Blocked);
    assert_eq!(
        r.on(Event::Allowed { id: 0, rev: 1 }),
        [Do::Write, Do::Run(act)]
    );
}

#[test]
fn cancellation_crashes_preserve_progress_and_write_errors_still_cut() {
    let mut disk = run();
    disk.on(Event::Stop);
    for death in 1..=6 {
        let mut live = disk.clone();
        let effects = live.on(Event::PowerOn);
        let [Do::Checkpoint(shutdown)] = effects.as_slice() else {
            panic!("{effects:?}")
        };
        let mut cut = false;
        assert_eq!(shutdown.execute(|| Err("full"), || cut = true), Err("full"));
        assert!(cut);
        let persisted = std::cell::RefCell::new(&mut disk);
        shutdown
            .execute(
                || {
                    **persisted.borrow_mut() = live;
                    Ok::<_, ()>(())
                },
                || {
                    assert_eq!(persisted.borrow().deaths, death);
                    assert_eq!(
                        persisted.borrow().state,
                        if death == 6 {
                            State::Ended
                        } else {
                            State::Stopping
                        }
                    );
                },
            )
            .unwrap();
    }
    assert_eq!(disk.why, Why::StillRunning);
    assert!(disk.on(Event::PowerOn).is_empty());
}

#[test]
fn deferred_input_is_read_even_if_the_gate_parks_the_call() {
    for delivery in [Delivery::Boundary, Delivery::FollowUp] {
        let mut r = to_judge(vec![Kind::Outward]);
        r.on(Event::Said {
            id: MessageId(7),
            delivery,
        });
        let effects = r.on(Event::Ask { id: 0, rev: 0 });
        assert_eq!(
            effects,
            [
                Do::Write,
                Do::AskPerson(r.acts[0].0),
                Do::Prepare { attempt: 2 }
            ]
        );
        assert_eq!(r.reading, Some(MessageId(7)));
    }
}
#[test]
fn exhaustion_requires_confirmation_or_lists_the_worker() {
    let mut r = to_judge(vec![Kind::Outward]);
    r.on(Event::Allowed { id: 0, rev: 0 });
    r.limits.deaths = 0;
    assert!(matches!(
        r.on(Event::PowerOn).as_slice(),
        [Do::Checkpoint(_)]
    ));
    assert_eq!((r.state, r.why), (State::Stopping, Why::KeepsDying));
    let mut lost = r.clone();
    lost.on(Event::PowerOn);
    assert_eq!(lost.why, Why::StillRunning);
    assert_eq!(lost.survivors, [r.acts[0].0]);
    assert_eq!(
        r.on(Event::Gone {
            cut: r.cuts,
            sure: true
        }),
        [Do::Write]
    );
    assert_eq!((r.state, r.why), (State::Ended, Why::KeepsDying));
}

#[test]
fn pending_words_preserve_the_approved_read() {
    let mut r = to_judge(vec![Kind::Read]);
    for e in [
        Event::Ask { id: 0, rev: 0 },
        Event::Said {
            id: MessageId(0),
            delivery: Delivery::Immediate,
        },
        Event::Ready { attempt: 2 },
        Event::Failed {
            attempt: 2,
            error: ModelError::Later,
        },
        Event::Yes { id: 0, rev: 0 },
        Event::Allowed { id: 0, rev: 0 },
        Event::Wake { attempt: 2 },
    ] {
        r.on(e);
    }
    assert_eq!(r.acts[0].1, Mark::Started(true));
    r.on(Event::PowerOn);
    r.on(Event::Gone {
        cut: r.cuts,
        sure: true,
    });
    assert_eq!(r.acts[0].1, Mark::Answered);
    assert_eq!(r.reading, Some(MessageId(0)));
    r.on(Event::Ready { attempt: 3 });
    assert_eq!(
        r.on(Event::Answered { attempt: 3 }),
        [Do::Write, Do::Judge(r.acts[0].0)]
    );
}
#[test]
fn recovery_rejects_old_worker_replies_and_reconstructs_notifications() {
    let mut r = to_judge(vec![Kind::Read]);
    r.on(Event::Allowed { id: 0, rev: 0 });
    let old = Do::Run(r.acts[0].0);
    r.on(Event::PowerOn);
    r.on(Event::Gone {
        cut: r.cuts,
        sure: true,
    });
    r.on(Event::Allowed { id: 0, rev: 0 });
    assert!(r.worker_reply(0, old, Event::Result { id: 0 }).is_empty());
    assert_eq!(r.acts[0].1, Mark::Started(false));
    r.on(Event::Said {
        id: MessageId(7),
        delivery: Delivery::Boundary,
    });
    r.on(Event::Stop);
    assert!(
        r.worker_reply(
            0,
            Do::Cut(2),
            Event::Gone {
                cut: r.cuts,
                sure: true
            }
        )
        .is_empty()
    );
    assert_eq!(r.state, State::Stopping);
    let effects = r.worker_reply(
        1,
        Do::Cut(2),
        Event::Gone {
            cut: r.cuts,
            sure: true,
        },
    );
    assert_eq!(r.terminal_notifications(), effects[2..]);
    assert_eq!(r.terminal_notifications().len(), 2);
}
