// SPDX-License-Identifier: AGPL-3.0-only
use psys_model::meter::Meter;
use psys_outlets::budget::{Charge, Completion, Deferred, Task};
use std::sync::Arc;

const BACKGROUND: [Task; 5] = [
    Task::Memory,
    Task::World,
    Task::Periodic,
    Task::Summary,
    Task::Judgment,
];

fn charge(tokens: u64) -> Charge {
    Charge {
        tokens,
        cost_micros: Some(1),
        incomplete: false,
    }
}

#[test]
fn no_number_of_calls_tokens_or_dollars_holds_back_any_work() {
    let meter = Arc::new(Meter::default());
    for task in BACKGROUND {
        for _ in 0..1_000 {
            let spent = Charge {
                tokens: 1_000_000,
                // A price nobody knows is no reason to stop either.
                cost_micros: None,
                incomplete: true,
            };
            meter
                .begin(task)
                .unwrap()
                .finish(spent, Completion::Completed);
        }
        let used = meter.totals(task);
        assert_eq!((used.calls, used.tokens), (1_000, 1_000_000_000));
        assert!(used.unknown_cost && used.incomplete);
    }
    for task in BACKGROUND {
        assert!(meter.begin(task).is_ok());
    }
}

#[test]
fn every_task_is_counted_by_itself() {
    let meter = Arc::new(Meter::default());
    for (task, tokens, end) in [
        (Task::Foreground, 500, Completion::Completed),
        (Task::Memory, 6, Completion::Failed),
        (Task::Judgment, 4, Completion::Interrupted),
        (Task::Foreground, 2, Completion::Failed),
    ] {
        meter.begin(task).unwrap().finish(charge(tokens), end);
    }
    let tokens = |task| meter.totals(task).tokens;
    assert_eq!(tokens(Task::Foreground), 502);
    assert_eq!(tokens(Task::Memory), 6);
    assert_eq!(tokens(Task::Judgment), 4);
    assert_eq!(meter.totals(Task::World).calls, 0);
}

#[test]
fn an_endless_row_of_failures_stops_that_task_alone() {
    let meter = Arc::new(Meter::new(1));
    let fail = |task| {
        let send = meter.begin(task).unwrap();
        send.finish(charge(0), Completion::Failed);
    };
    fail(Task::World);
    fail(Task::World);
    assert_eq!(meter.begin(Task::World).err(), Some(Deferred::Retries));
    assert!(meter.begin(Task::Memory).is_ok());
    // Their gateway has to hear of every failure to report an outage.
    for _ in 0..10 {
        fail(Task::Judgment);
        fail(Task::Foreground);
    }
    assert!(meter.begin(Task::Judgment).is_ok());
    assert!(meter.begin(Task::Foreground).is_ok());
}

#[test]
fn a_judgment_never_waits_for_other_background_work() {
    for task in [Task::Memory, Task::World, Task::Summary, Task::Periodic] {
        let meter = Arc::new(Meter::default());
        let worker = meter.begin(task).unwrap();
        let judge = meter.begin(Task::Judgment).unwrap();
        assert_eq!(meter.begin(Task::Judgment).err(), Some(Deferred::Busy));
        assert_eq!(meter.begin(task).err(), Some(Deferred::Busy));
        worker.finish(charge(2), Completion::Completed);
        assert!(meter.begin(Task::Memory).is_ok());
        judge.finish(charge(1), Completion::Interrupted);
        assert!(meter.begin(Task::Judgment).is_ok());
        assert_eq!(meter.totals(Task::Judgment).tokens, 1);
    }
}

/// The memory belongs to the conversation, which waits for no space.
#[test]
fn the_spaces_and_other_background_work_never_wait_for_each_other() {
    let meter = Arc::new(Meter::default());
    let space = meter.begin(Task::World).unwrap();
    let memory = meter.begin(Task::Memory).unwrap();
    for task in [Task::World, Task::Memory, Task::Periodic] {
        assert_eq!(meter.begin(task).err(), Some(Deferred::Busy));
    }
    drop(space);
    assert!(meter.begin(Task::World).is_ok());
    drop(memory);
    assert!(meter.begin(Task::Periodic).is_ok());
}

/// A long conversation cannot go on without its summary.
#[test]
fn a_summary_never_waits_for_memory_and_memory_never_for_a_summary() {
    let meter = Arc::new(Meter::default());
    let memory = meter.begin(Task::Memory).unwrap();
    let summary = meter.begin(Task::Summary).unwrap();
    assert_eq!(meter.begin(Task::Summary).err(), Some(Deferred::Busy));
    drop(memory);
    assert!(meter.begin(Task::Periodic).is_ok());
    drop(summary);
    assert!(meter.begin(Task::Summary).is_ok());
}

#[test]
fn a_send_that_is_dropped_frees_its_place_and_is_counted_as_unknown() {
    let meter = Arc::new(Meter::default());
    drop(meter.begin(Task::Memory).unwrap());
    let used = meter.totals(Task::Memory);
    assert_eq!(used.calls, 1);
    assert!(used.incomplete && used.unknown_cost);
    assert!(meter.begin(Task::Memory).is_ok());
}

#[test]
fn a_late_price_is_counted_once_and_is_no_call() {
    let meter = Arc::new(Meter::default());
    let worker = meter.begin(Task::World).unwrap();
    assert!(!meter.is_settled("one"));
    assert!(meter.settle_late(Task::World, "one".into(), charge(120)));
    assert!(!meter.settle_late(Task::World, "one".into(), charge(120)));
    assert!(meter.is_settled("one"));
    let used = meter.totals(Task::World);
    assert_eq!((used.tokens, used.calls), (120, 0));
    worker.finish(charge(1), Completion::Completed);
}

#[test]
fn racing_senders_get_exactly_one_place_each() {
    let meter = Arc::new(Meter::default());
    let tasks = [
        Task::Memory,
        Task::World,
        Task::Periodic,
        Task::Summary,
        Task::Summary,
        Task::Judgment,
        Task::Judgment,
    ];
    let start = std::sync::Barrier::new(tasks.len());
    let winners = std::thread::scope(|scope| {
        let (start, meter) = (&start, &meter);
        let calls = tasks.map(|task| {
            scope.spawn(move || {
                start.wait();
                meter.begin(task)
            })
        });
        // Keep every permit until all competitors have tried.
        calls.map(|call| call.join().unwrap())
    });
    let mut admitted = [0; 4];
    for (task, result) in tasks.into_iter().zip(&winners) {
        match result {
            Ok(_) => {
                let slot = match task {
                    Task::World => 0,
                    Task::Judgment => 1,
                    Task::Summary => 2,
                    _ => 3,
                };
                admitted[slot] += 1;
            }
            Err(reason) => assert_eq!(*reason, Deferred::Busy),
        }
    }
    assert_eq!(admitted, [1; 4]);
}
