// SPDX-License-Identifier: AGPL-3.0-only
use psys_loop::{Do, Event, Found, Limits, Mark, ModelError, Run, State, Why};
use psys_types::{Delivery, Kind, MessageId};
use std::sync::{Barrier, mpsc};

const LIMITS: Limits = Limits {
    turns: 10,
    retries: 1,
    deaths: 3,
    all_deaths: 5,
};
fn thinking() -> Run {
    Run::restore(LIMITS, [Event::Go, Event::Ready { attempt: 1 }]).0
}

const OVERFLOW: Event = Event::Failed {
    attempt: 1,
    error: ModelError::TooLong,
};
const LATER: Event = Event::Failed {
    attempt: 1,
    error: ModelError::Later,
};
const DONE: Event = Event::Compacted {
    attempt: 1,
    success: true,
};

#[test]
fn compacting_wait_survives_power_on_and_immediate_until_the_matching_wake() {
    let (mut run, effects) = Run::restore(
        LIMITS,
        [Event::Go, Event::Ready { attempt: 1 }, OVERFLOW, LATER],
    );
    assert_eq!(effects, [Do::Write, Do::WakeLater { attempt: 1 }]);
    assert_eq!(run.state, State::Compacting);
    assert_eq!(run.fails, 1);
    assert!(run.on(DONE).is_empty());
    assert!(run.on(LATER).is_empty());
    assert_eq!(run.on(said(42, Delivery::Immediate)), [Do::Write]);
    assert_eq!(run.on(Event::PowerOn), [Do::WakeLater { attempt: 1 }]);
    assert_eq!(run.all_deaths, 0);
    assert!(run.on(Event::Wake { attempt: 2 }).is_empty());
    assert_eq!(
        run.on(Event::Wake { attempt: 1 }),
        [Do::Write, Do::Compact { attempt: 1 }]
    );
    assert!(run.on(Event::Wake { attempt: 1 }).is_empty());
    assert_eq!(run.on(DONE), [Do::Write, Do::Prepare { attempt: 2 }]);
    assert_eq!(run.reading, Some(MessageId(42)));
    run.on(Event::Ready { attempt: 2 });
    run.on(Event::Failed {
        attempt: 2,
        error: ModelError::Later,
    });
    assert_eq!(run.why, Why::ModelFailed);
}

#[test]
fn stop_during_compacting_wait_invalidates_wake_before_confirmation() {
    let mut run = thinking();
    run.on(OVERFLOW);
    run.on(LATER);
    assert!(run.retry);
    assert_eq!(run.on(Event::Stop), [Do::Cut(1), Do::Write]);
    assert!(!run.retry);
    assert!(run.on(Event::Wake { attempt: 1 }).is_empty());
    assert!(run.on(DONE).is_empty());
    assert!(
        run.on(Event::Gone { cut: 1, sure: true })
            .contains(&Do::TellStopped)
    );
    assert_eq!(run.why, Why::Stopped);
}

#[test]
fn existing_length_journal_reissues_only_unfinished_compaction() {
    let events = [
        Event::Go,
        Event::Ready { attempt: 1 },
        OVERFLOW,
        Event::PowerOn,
        DONE,
        Event::Ready { attempt: 2 },
        Event::Failed {
            attempt: 2,
            error: ModelError::Later,
        },
        Event::PowerOn,
    ];
    let (run, effects) = Run::restore(LIMITS, events[..4].iter().cloned());
    assert_eq!(effects, [Do::Write, Do::Compact { attempt: 1 }]);
    assert_eq!(run.all_deaths, 1);
    let (mut run, effects) = Run::restore(LIMITS, events);
    assert_eq!(effects, [Do::WakeLater { attempt: 2 }]);
    assert_eq!(
        run.on(Event::Wake { attempt: 2 }),
        [Do::Write, Do::Prepare { attempt: 3 }]
    );
    run.on(Event::Ready { attempt: 3 });
    run.on(Event::Failed {
        attempt: 3,
        error: ModelError::TooLong,
    });
    assert_eq!(run.why, Why::ModelFailed);
}

fn said(id: u64, delivery: Delivery) -> Event {
    Event::Said {
        id: MessageId(id),
        delivery,
    }
}

#[test]
fn boundary_finishes_all_calls_and_wakes_after_plain_answer() {
    let mut run = thinking();
    assert_eq!(run.on(said(1, Delivery::Boundary)), [Do::Write]);
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![Kind::Read, Kind::Outward],
    });
    for id in 0..2 {
        assert_eq!(
            run.on(Event::Allowed { id, rev: 0 }),
            [Do::Write, Do::Run(run.acts[id as usize].0)]
        );
        assert!(run.reading.is_none());
        run.on(Event::Result { id });
    }
    assert_eq!(run.reading, Some(MessageId(1)));
    run.on(Event::Ready { attempt: 2 });
    run.on(said(2, Delivery::Boundary));
    assert_eq!(
        run.on(Event::Answered { attempt: 2 }),
        [Do::Write, Do::Prepare { attempt: 3 }]
    );
    assert_eq!(run.consumed, [MessageId(1)]);
    assert_eq!(run.reading, Some(MessageId(2)));
    run.on(Event::Ready { attempt: 3 });
    run.on(Event::Answered { attempt: 3 });
    assert_eq!(run.why, Why::Answer);
    assert_eq!(run.consumed, [MessageId(1), MessageId(2)]);
}

#[test]
fn follow_ups_wait_for_a_plain_answer_and_advance_one_at_a_time() {
    let mut run = thinking();
    run.on(said(1, Delivery::FollowUp));
    run.on(said(2, Delivery::FollowUp));
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![Kind::Read],
    });
    run.on(Event::Denied { id: 0, rev: 0 });
    assert_eq!(run.reading, None);
    for attempt in 2..=3 {
        run.on(Event::Ready { attempt });
        run.on(Event::Answered { attempt });
        assert_eq!(run.reading, Some(MessageId(attempt - 1)));
        assert!(run.on(said(1, Delivery::FollowUp)).is_empty());
    }
    run.on(Event::PowerOn);
    assert_eq!(run.reading, Some(MessageId(2)));
    run.on(Event::Ready { attempt: 5 });
    run.on(Event::Answered { attempt: 5 });
    assert_eq!(run.why, Why::Answer);
    assert_eq!(run.consumed, [MessageId(1), MessageId(2)]);
}

#[test]
fn every_delivery_wakes_a_waiter_without_losing_the_question() {
    for delivery in [Delivery::Immediate, Delivery::Boundary, Delivery::FollowUp] {
        let mut run = thinking();
        run.on(Event::Called {
            attempt: 1,
            kinds: vec![Kind::Read],
        });
        run.on(Event::Ask { id: 0, rev: 0 });
        assert_eq!(
            run.on(said(1, delivery)),
            [Do::Write, Do::Prepare { attempt: 2 }]
        );
        assert_eq!(run.reading, Some(MessageId(1)));
        run.on(Event::Ready { attempt: 2 });
        run.on(Event::Answered { attempt: 2 });
        assert_eq!(run.state, State::Parked);
        assert_eq!(run.acts[0].1, Mark::Waiting);
        assert_eq!(run.consumed, [MessageId(1)]);
    }
}

#[test]
fn late_outcomes_need_one_more_request_within_the_turn_budget() {
    for (kind, gate, outcome, mark) in [
        (
            Kind::Child,
            Event::Allowed { id: 0, rev: 0 },
            Event::ChildDone { id: 0 },
            Mark::Done,
        ),
        (
            Kind::Outward,
            Event::Ask { id: 0, rev: 0 },
            Event::No { id: 0, rev: 0 },
            Mark::Blocked,
        ),
    ] {
        let journal = [
            Event::Go,
            Event::Ready { attempt: 1 },
            Event::Called {
                attempt: 1,
                kinds: vec![kind],
            },
            gate,
            said(1, Delivery::Immediate),
            Event::Ready { attempt: 2 },
            outcome.clone(),
            Event::Answered { attempt: 2 },
        ];
        let limits = Limits { turns: 3, ..LIMITS };
        let (mut run, effects) = Run::restore(limits, journal.iter().cloned());
        assert_eq!(effects, [Do::Write, Do::Prepare { attempt: 3 }]);
        assert_eq!(run.acts[0].1, mark);
        assert_eq!(run.consumed, [MessageId(1)]);
        assert_eq!(run.reading, None);

        let mut recovered = run.clone();
        assert_eq!(
            recovered.on(Event::PowerOn),
            [Do::Write, Do::Prepare { attempt: 4 }]
        );
        assert!(recovered.on(Event::Ready { attempt: 3 }).is_empty());
        for (r, attempt) in [(&mut run, 3), (&mut recovered, 4)] {
            assert_eq!(
                r.on(Event::Ready { attempt }),
                [Do::Write, Do::CallModel { attempt }]
            );
            assert!(r.on(outcome.clone()).is_empty());
            assert_eq!(r.on(Event::Answered { attempt }), [Do::Cut(1), Do::Write]);
            assert_eq!((r.turns, r.why), (3, Why::Answer));
        }

        let (limited, effects) = Run::restore(Limits { turns: 2, ..LIMITS }, journal);
        assert_eq!(effects, [Do::Cut(1), Do::Write]);
        assert_eq!((limited.turns, limited.why), (2, Why::Limit));
        assert_eq!(limited.acts[0].1, mark);
    }
}

#[test]
fn missing_child_result_keeps_the_run_parked_across_recovery() {
    let mut run = thinking();
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![Kind::Child],
    });
    run.on(Event::Allowed { id: 0, rev: 0 });
    run.on(said(1, Delivery::Immediate));
    run.on(Event::Ready { attempt: 2 });
    assert_eq!(run.on(Event::Answered { attempt: 2 }), [Do::Write]);
    assert_eq!(run.state, State::Parked);
    assert_eq!(run.on(Event::PowerOn), [Do::Spawn(run.acts[0].0)]);
    assert_eq!(run.acts[0].1, Mark::Handed);
    assert_eq!(
        run.on(Event::ChildDone { id: 0 }),
        [Do::Write, Do::Prepare { attempt: 3 }]
    );
    run.on(Event::Ready { attempt: 3 });
    run.on(Event::Answered { attempt: 3 });
    assert_eq!(run.why, Why::Answer);
}

#[test]
fn immediate_checks_the_cut_outward_and_blocks_unstarted_calls() {
    let mut run = thinking();
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![Kind::Outward, Kind::Read],
    });
    run.on(Event::Allowed { id: 0, rev: 0 });
    let act = run.acts[0].0;
    assert_eq!(
        run.on(said(7, Delivery::Immediate)),
        [Do::Write, Do::Cut(1)]
    );
    assert_eq!(run.state, State::Reviving);
    assert!(run.on(Event::Result { id: 0 }).is_empty());
    assert!(
        run.on(Event::Checked {
            id: 0,
            found: Found::Not
        })
        .is_empty()
    );
    assert_eq!(
        run.on(Event::Gone { cut: 1, sure: true }),
        [Do::Write, Do::Check(act)]
    );
    assert!(run.on(Event::Result { id: 0 }).is_empty());
    assert_eq!(
        run.on(Event::Checked {
            id: 0,
            found: Found::CannotTell
        }),
        [Do::Write, Do::Prepare { attempt: 2 }]
    );
    assert_eq!(run.acts[0].1, Mark::Unknown);
    assert_eq!(run.acts[1].1, Mark::Blocked);
    assert_eq!(run.reading, Some(MessageId(7)));
}

#[test]
fn deferred_words_wait_for_outward_and_preserve_unstarted_calls() {
    for delivery in [Delivery::Boundary, Delivery::FollowUp] {
        let mut run = thinking();
        run.on(Event::Called {
            attempt: 1,
            kinds: vec![Kind::Outward, Kind::Read],
        });
        run.on(Event::Allowed { id: 0, rev: 0 });
        assert_eq!(run.on(said(7, delivery)), [Do::Write]);
        assert_eq!(run.state, State::Acting);
        assert_eq!(
            run.on(Event::Result { id: 0 }),
            [Do::Write, Do::Judge(run.acts[1].0)]
        );
        assert_eq!(run.acts[0].1, Mark::Done);
        assert_eq!(run.acts[1].1, Mark::Proposed);
    }
}

#[test]
fn truncation_discards_every_call_and_returns_unread_words() {
    let mut run = thinking();
    run.on(said(1, Delivery::FollowUp));
    let effects = run.on(Event::CutOff {
        attempt: 1,
        kinds: vec![Kind::Read, Kind::Outward, Kind::Child],
    });
    assert_eq!(run.why, Why::CutOff);
    assert!(run.acts.is_empty());
    assert_eq!(
        effects,
        [
            Do::Cut(1),
            Do::Write,
            Do::ReturnUnread {
                id: MessageId(1),
                delivery: Delivery::FollowUp
            }
        ]
    );
}

#[test]
fn turn_limit_returns_each_undelivered_message_in_arrival_order() {
    let mut run = thinking();
    run.limits.turns = 1;
    run.on(said(3, Delivery::FollowUp));
    run.on(said(4, Delivery::Boundary));
    let effects = run.on(Event::Answered { attempt: 1 });
    assert_eq!(run.why, Why::Limit);
    assert_eq!(
        effects,
        [
            Do::Cut(1),
            Do::Write,
            Do::ReturnUnread {
                id: MessageId(3),
                delivery: Delivery::FollowUp
            },
            Do::ReturnUnread {
                id: MessageId(4),
                delivery: Delivery::Boundary
            }
        ]
    );
}

#[test]
fn reads_overlap_and_finish_in_reverse_before_the_outward_action() {
    let mut run = thinking();
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![
            Kind::Read,
            Kind::Read,
            Kind::Read,
            Kind::Outward,
            Kind::Read,
        ],
    });
    for id in 0..2 {
        assert!(matches!(
            run.on(Event::Allowed { id, rev: 0 }).as_slice(),
            [Do::Write, Do::Judge(_)]
        ));
    }
    let batch = run.on(Event::Allowed { id: 2, rev: 0 });
    assert!(matches!(
        batch.as_slice(),
        [Do::Write, Do::Run(_), Do::Run(_), Do::Run(_)]
    ));
    let barrier = Barrier::new(3);
    std::thread::scope(|scope| {
        let mut workers = vec![];
        let barrier = &barrier;
        for effect in &batch[1..] {
            let Do::Run(a) = *effect else { unreachable!() };
            assert_eq!(a.kind, Kind::Read);
            let (tx, rx) = mpsc::channel();
            let task = scope.spawn(move || {
                barrier.wait();
                rx.recv().unwrap();
                Event::Result { id: a.id }
            });
            workers.push((tx, task));
        }
        while let Some((tx, task)) = workers.pop() {
            tx.send(()).unwrap();
            let effects = run.on(task.join().unwrap());
            if workers.is_empty() {
                assert_eq!(effects, [Do::Write, Do::Judge(run.acts[3].0)]);
            } else {
                assert_eq!(effects, [Do::Write]);
            }
        }
    });
    assert_eq!(
        run.on(Event::Allowed { id: 3, rev: 0 }),
        [Do::Write, Do::Run(run.acts[3].0)]
    );
    assert_eq!(
        run.on(Event::Result { id: 3 }),
        [Do::Write, Do::Judge(run.acts[4].0)]
    );
}

#[test]
fn wide_batches_and_stale_answers() {
    let mut run = thinking();
    run.on(Event::Called {
        attempt: 1,
        kinds: vec![Kind::Read; 300],
    });
    for id in 0..299 {
        run.on(Event::Allowed { id, rev: 0 });
    }
    assert!(
        run.on(Event::Allowed {
            id: u64::MAX,
            rev: 0
        })
        .is_empty()
    );
    assert!(run.on(Event::Allowed { id: 299, rev: 256 }).is_empty());
    let effects = run.on(Event::Allowed { id: 299, rev: 0 });
    assert_eq!(effects.len(), 301);
    for (id, effect) in effects[1..].iter().enumerate() {
        assert_eq!(run.acts[id].0.id, id as u64);
        assert_eq!(*effect, Do::Run(run.acts[id].0));
    }
    run.on(Event::Said {
        id: MessageId(1),
        delivery: Delivery::Immediate,
    });
    assert!(run.acts.iter().all(|(_, m)| *m == Mark::Cut));
    assert!(run.on(Event::Result { id: 299 }).is_empty());
    assert!(run.on(Event::Answered { attempt: 1 }).is_empty());
    assert_eq!(run.unread, [(MessageId(1), Delivery::Immediate)]);
}

#[test]
fn replay_every_prefix_then_reconcile_before_retry() {
    let events = [
        Event::Go,
        Event::Ready { attempt: 1 },
        Event::Called {
            attempt: 1,
            kinds: vec![Kind::Outward],
        },
        Event::Ask { id: 0, rev: 0 },
        Event::Yes { id: 0, rev: 0 },
        Event::Allowed { id: 0, rev: 0 },
    ];
    let mut live = Run::new(LIMITS);
    assert_eq!(Run::restore(LIMITS, []), (live.clone(), vec![]));
    for (i, event) in events.iter().enumerate() {
        let effects = live.on(event.clone());
        assert_eq!(
            Run::restore(LIMITS, events[..=i].iter().cloned()),
            (live.clone(), effects)
        );
    }
    let (mut run, _) = Run::restore(LIMITS, events);
    assert_eq!(run.on(Event::PowerOn), [Do::Write, Do::Cut(1)]);
    assert_eq!(
        run.on(Event::Gone { cut: 1, sure: true }),
        [Do::Write, Do::Check(run.acts[0].0)]
    );
    run.on(Event::Checked {
        id: 0,
        found: Found::Not,
    });
    assert_eq!(run.acts[0].0.rev, 1);
    assert!(run.on(Event::Allowed { id: 0, rev: 0 }).is_empty());
    assert_eq!(run.acts[0].1, Mark::Proposed);
}

#[test]
fn compaction_has_a_separate_budget_and_restarts_safely() {
    let mut run = thinking();
    let compact = [Do::Write, Do::Compact { attempt: 1 }];
    assert_eq!(
        run.on(Event::Failed {
            attempt: 1,
            error: ModelError::TooLong
        }),
        compact
    );
    assert_eq!(run.on(Event::PowerOn), compact);
    assert!(
        run.on(Event::Compacted {
            attempt: 0,
            success: true
        })
        .is_empty()
    );
    assert_eq!(
        run.on(Event::Compacted {
            attempt: 1,
            success: true
        }),
        [Do::Write, Do::Prepare { attempt: 2 }]
    );
    assert_eq!((run.fails, run.turns), (0, 0));
    run.on(Event::Ready { attempt: 2 });
    assert_eq!(
        run.on(Event::Failed {
            attempt: 2,
            error: ModelError::Later
        }),
        [Do::Write, Do::WakeLater { attempt: 2 }]
    );
    assert_eq!(run.fails, 1);
    run.on(Event::Wake { attempt: 2 });
    run.on(Event::Ready { attempt: 3 });
    run.on(Event::Failed {
        attempt: 3,
        error: ModelError::TooLong,
    });
    assert_eq!(run.why, Why::ModelFailed);
    assert_eq!(run.fails, 1);
}

#[test]
fn failed_compaction_and_fatal_errors_end_without_retries() {
    for error in [ModelError::TooLong, ModelError::Fatal] {
        let mut run = thinking();
        run.on(Event::Failed { attempt: 1, error });
        if error == ModelError::TooLong {
            run.on(Event::Compacted {
                attempt: 1,
                success: false,
            });
        }
        assert_eq!(
            (run.state, run.why, run.fails),
            (State::Ended, Why::ModelFailed, 0)
        );
    }
}

/// One child in the background after its delegation was allowed.
fn beside_a_child(kinds: Vec<Kind>) -> Run {
    let mut run = thinking();
    run.on(Event::Called { attempt: 1, kinds });
    let effects = run.on(Event::Background { id: 0, rev: 0 });
    assert!(effects.contains(&Do::Spawn(run.acts[0].0)));
    run
}

#[test]
fn a_background_child_lets_the_model_go_on_and_wakes_it_once_with_the_result() {
    let mut run = beside_a_child(vec![Kind::Child]);
    assert_eq!(run.state, State::Preparing);
    run.on(Event::Ready { attempt: 2 });
    run.on(Event::Called {
        attempt: 2,
        kinds: vec![Kind::Read],
    });
    run.on(Event::Allowed { id: 1, rev: 0 });
    assert_eq!(
        run.on(Event::Result { id: 1 }),
        [Do::Write, Do::Prepare { attempt: 3 }]
    );
    run.on(Event::Ready { attempt: 3 });
    // With nothing left to do the run waits instead of asking again or ending.
    assert_eq!(run.on(Event::Answered { attempt: 3 }), [Do::Write]);
    assert_eq!(run.state, State::Parked);
    assert_eq!(run.on(Event::PowerOn), [Do::Spawn(run.acts[0].0)]);
    assert_eq!(
        run.on(Event::ChildDone { id: 0 }),
        [Do::Write, Do::Prepare { attempt: 4 }]
    );
    run.on(Event::Ready { attempt: 4 });
    run.on(Event::Answered { attempt: 4 });
    assert_eq!(run.why, Why::Answer);
}

#[test]
fn each_background_result_is_told_while_a_plain_child_still_holds_the_run() {
    let both = |second: Event| {
        let mut run = beside_a_child(vec![Kind::Child, Kind::Child]);
        run.on(second);
        run
    };
    let mut run = both(Event::Background { id: 1, rev: 0 });
    run.on(Event::Ready { attempt: 2 });
    // The first one ends while the model still thinks.
    run.on(Event::ChildDone { id: 0 });
    run.on(Event::Answered { attempt: 2 });
    assert_eq!(run.state, State::Preparing);
    run.on(Event::Ready { attempt: 3 });
    run.on(Event::Answered { attempt: 3 });
    assert_eq!(run.state, State::Parked);

    let mut run = both(Event::Allowed { id: 1, rev: 0 });
    assert_eq!(run.state, State::Parked);
    run.on(Event::ChildDone { id: 0 });
    assert_eq!(run.state, State::Parked);
    run.on(Event::ChildDone { id: 1 });
    assert_eq!(run.state, State::Preparing);
}

#[test]
fn a_failing_model_does_not_spin_beside_a_background_child() {
    let mut run = beside_a_child(vec![Kind::Child]);
    run.on(Event::Ready { attempt: 2 });
    run.on(Event::Failed {
        attempt: 2,
        error: ModelError::Fatal,
    });
    assert_eq!(run.state, State::Parked);
    assert_eq!(run.on(Event::Stop), [Do::Cut(1), Do::Write]);
}
