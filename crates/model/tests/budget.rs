// SPDX-License-Identifier: AGPL-3.0-only
use psyche_model::budget::{Budget, Limits};
use psyche_outlets::budget::{Charge, Completion, Deferred, Task};
use std::{path::PathBuf, sync::Arc};

fn path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "psyche-budget-{}-{tag}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

const LIMITS: Limits = Limits {
    window_seconds: None,
    tokens: 10,
    calls: 3,
    retries: 1,
    cost_micros: Some(30),
};

fn charge(tokens: u64) -> Charge {
    Charge {
        tokens,
        cost_micros: Some(1),
        incomplete: false,
    }
}

#[test]
fn partial_attempts_accumulate_across_workers_but_chat_stays_separate_after_restart() {
    let file = path("tokens");
    let open = || Arc::new(Budget::open(&file, LIMITS).unwrap());
    let budget = open();
    budget
        .begin(Task::Foreground)
        .unwrap()
        .finish(charge(500), Completion::Completed);
    budget.begin(Task::Memory).unwrap().finish(
        Charge {
            incomplete: true,
            ..charge(6)
        },
        Completion::Failed,
    );
    budget
        .begin(Task::Judgment)
        .unwrap()
        .finish(charge(4), Completion::Failed);
    drop(budget);
    let budget = open();
    assert_eq!(budget.totals(Task::Foreground).tokens, 500);
    assert_eq!(budget.totals(Task::Memory).tokens, 6);
    assert_eq!(budget.totals(Task::Judgment).tokens, 4);
    assert_eq!(budget.begin(Task::Summary).err(), Some(Deferred::Tokens));
    budget
        .begin(Task::Foreground)
        .unwrap()
        .finish(charge(2), Completion::Completed);
    assert_eq!(budget.totals(Task::Foreground).tokens, 502);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn retry_and_batch_exhaustion_defer_even_zero_token_attempts() {
    let file = path("tries");
    let budget = Arc::new(Budget::open(&file, LIMITS).unwrap());
    for _ in 0..2 {
        budget
            .begin(Task::World)
            .unwrap()
            .finish(charge(0), Completion::Failed);
    }
    assert_eq!(budget.begin(Task::World).err(), Some(Deferred::Retries));
    budget
        .begin(Task::Periodic)
        .unwrap()
        .finish(charge(0), Completion::Completed);
    assert_eq!(budget.begin(Task::Memory).err(), Some(Deferred::Calls));
    std::fs::remove_file(file).unwrap();
}

#[test]
fn an_unsettled_send_cannot_be_overbooked_or_forgotten() {
    let file = path("crash");
    let budget = Arc::new(Budget::open(&file, LIMITS).unwrap());
    let outstanding = budget.begin(Task::Periodic).unwrap();
    assert_eq!(budget.begin(Task::World).err(), Some(Deferred::Busy));
    budget
        .begin(Task::Judgment)
        .unwrap()
        .finish(charge(1), Completion::Completed);
    assert!(Budget::open(&file, LIMITS).is_err());
    budget
        .begin(Task::Foreground)
        .unwrap()
        .finish(charge(3), Completion::Completed);
    drop(outstanding);
    drop(budget);
    let resumed = Arc::new(Budget::open(&file, LIMITS).unwrap());
    assert_eq!(
        resumed.begin(Task::Memory).err(),
        Some(Deferred::Unconfirmed)
    );
    assert_eq!(
        resumed.begin(Task::Judgment).err(),
        Some(Deferred::Unconfirmed)
    );
    assert_eq!(resumed.totals(Task::Judgment).tokens, 1);
    assert_eq!(resumed.totals(Task::Foreground).tokens, 3);
    resumed
        .begin(Task::Foreground)
        .unwrap()
        .finish(charge(1), Completion::Failed);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn unknown_or_exhausted_cost_and_damaged_ledger_never_grant_more_credit() {
    for cost in [None, Some(30)] {
        let file = path("cost");
        let budget = Arc::new(Budget::open(&file, LIMITS).unwrap());
        budget.reserve_judgments();
        let judgment = budget.begin(Task::Judgment).unwrap();
        budget.begin(Task::Memory).unwrap().finish(
            Charge {
                cost_micros: cost,
                ..charge(1)
            },
            Completion::Failed,
        );
        // The judgment still has credit in its own share, but the shared
        // ceiling takes precedence once the worker reports its charge.
        judgment.finish(charge(1), Completion::Completed);
        assert_eq!(budget.begin(Task::Judgment).err(), Some(Deferred::Cost));
        drop(budget);
        let resumed = Arc::new(Budget::open(&file, LIMITS).unwrap());
        assert_eq!(resumed.begin(Task::Summary).err(), Some(Deferred::Cost));
        drop(resumed);
        std::fs::write(&file, "{").unwrap();
        let damaged = Arc::new(Budget::open(&file, LIMITS).unwrap());
        assert_eq!(
            damaged.begin(Task::Summary).err(),
            Some(Deferred::Unconfirmed)
        );
        damaged
            .begin(Task::Foreground)
            .unwrap()
            .finish(charge(3), Completion::Completed);
        drop(damaged);
        let resumed = Arc::new(Budget::open(&file, LIMITS).unwrap());
        assert_eq!(resumed.totals(Task::Foreground).tokens, 3);
        assert_eq!(
            resumed.begin(Task::Summary).err(),
            Some(Deferred::Unconfirmed)
        );
        std::fs::remove_file(file).unwrap();
    }
}

#[test]
fn failed_judgments_stay_admitted_so_their_gateway_can_report_the_outage() {
    let file = path("judgment");
    let limits = Limits {
        calls: 10,
        retries: 0,
        ..LIMITS
    };
    let budget = Arc::new(Budget::open(&file, limits).unwrap());
    for _ in 0..4 {
        budget
            .begin(Task::Judgment)
            .unwrap()
            .finish(charge(0), Completion::Failed);
    }
    drop(budget);
    let budget = Arc::new(Budget::open(&file, limits).unwrap());
    assert!(budget.begin(Task::Judgment).is_ok());
    std::fs::remove_file(file).unwrap();
}

#[test]
fn judgment_can_overlap_one_background_send_and_replay_either_receipt_order() {
    for task in [Task::Memory, Task::World, Task::Summary, Task::Periodic] {
        let file = path("overlap");
        let open = || Arc::new(Budget::open(&file, LIMITS).unwrap());
        let budget = open();
        let worker = budget.begin(task).unwrap();
        let judge = budget.begin(Task::Judgment).unwrap();
        assert_eq!(budget.begin(Task::Judgment).err(), Some(Deferred::Busy));
        assert_eq!(budget.begin(Task::Memory).err(), Some(Deferred::Busy));
        if task == Task::Memory {
            worker.finish(charge(2), Completion::Completed);
            judge.finish(charge(1), Completion::Interrupted);
        } else {
            judge.finish(charge(1), Completion::Interrupted);
            worker.finish(charge(2), Completion::Completed);
        }
        drop(budget);
        let resumed = open();
        assert_eq!(resumed.totals(task).tokens, 2);
        assert_eq!(resumed.totals(Task::Judgment).tokens, 1);
        let last = resumed.begin(Task::Judgment).unwrap();
        assert_eq!(resumed.begin(task).err(), Some(Deferred::Calls));
        last.finish(charge(1), Completion::Completed);
        std::fs::remove_file(file).unwrap();
    }
}

#[test]
fn legacy_receipts_count_toward_their_own_share_when_the_route_is_bound() {
    let file = path("legacy");
    std::fs::write(
        &file,
        r#"{"Started":{"task":"Judgment","at":1}}
{"Receipt":{"task":"Judgment","charge":{"tokens":5,"cost_micros":1,"incomplete":false},"completion":"Completed"}}
"#,
    ).unwrap();
    let budget = Arc::new(Budget::open(&file, LIMITS).unwrap());
    budget.reserve_judgments();
    assert_eq!(budget.begin(Task::Judgment).err(), Some(Deferred::Tokens));
    budget
        .begin(Task::Memory)
        .unwrap()
        .finish(charge(1), Completion::Completed);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn each_slot_keeps_its_share_of_calls_tokens_and_cost() {
    for (limits, reason) in [
        (Limits { calls: 4, ..LIMITS }, Deferred::Calls),
        (
            Limits {
                calls: 10,
                tokens: 4,
                ..LIMITS
            },
            Deferred::Tokens,
        ),
        (
            Limits {
                calls: 10,
                cost_micros: Some(4),
                ..LIMITS
            },
            Deferred::Cost,
        ),
    ] {
        for (first, second) in [
            (Task::Memory, Task::Judgment),
            (Task::Judgment, Task::Memory),
        ] {
            let file = path("shares");
            let open = || {
                let budget = Arc::new(Budget::open(&file, limits).unwrap());
                budget.reserve_judgments();
                budget
            };
            for task in [first, second] {
                let budget = open();
                for _ in 0..2 {
                    budget
                        .begin(task)
                        .unwrap()
                        .finish(charge(1), Completion::Completed);
                }
                assert_eq!(budget.begin(task).err(), Some(reason));
            }
            std::fs::remove_file(file).unwrap();
        }
    }
}

#[test]
fn a_crash_with_both_slots_open_needs_reconciliation_before_either_can_resume() {
    let file = path("unsettled");
    let open = || Arc::new(Budget::open(&file, LIMITS).unwrap());
    let budget = open();
    let judgment = budget.begin(Task::Judgment).unwrap();
    let worker = budget.begin(Task::Summary).unwrap();
    drop((judgment, worker, budget));
    let resumed = open();
    for task in [Task::Judgment, Task::Memory] {
        assert_eq!(resumed.begin(task).err(), Some(Deferred::Unconfirmed));
    }
    resumed
        .begin(Task::Foreground)
        .unwrap()
        .finish(charge(1), Completion::Completed);
    std::fs::remove_file(file).unwrap();
}

fn reserved_budget(dir: &tempfile::TempDir) -> Arc<Budget> {
    let limits = Limits {
        calls: 6,
        cost_micros: None,
        ..LIMITS
    };
    let budget = Arc::new(Budget::open(&dir.path().join("ledger"), limits).unwrap());
    budget.reserve_judgments();
    budget
}

#[test]
fn racing_senders_admit_exactly_one_per_slot() {
    let dir = tempfile::tempdir().unwrap();
    let budget = reserved_budget(&dir);
    let tasks = [
        Task::Memory,
        Task::World,
        Task::Periodic,
        Task::Summary,
        Task::Judgment,
        Task::Judgment,
    ];
    let start = std::sync::Barrier::new(tasks.len());
    let winners = std::thread::scope(|scope| {
        let (start, budget) = (&start, &budget);
        let calls = tasks.map(|task| {
            scope.spawn(move || {
                start.wait();
                budget.begin(task)
            })
        });
        // Keep every permit live until all competitors have tried admission.
        calls.map(|call| call.join().unwrap())
    });
    let mut admitted = [0, 0];
    for (task, result) in tasks.into_iter().zip(winners) {
        match result {
            Ok(permit) => {
                admitted[usize::from(task == Task::Judgment)] += 1;
                permit.finish(charge(1), Completion::Completed);
            }
            Err(reason) => assert_eq!(reason, Deferred::Busy),
        }
    }
    assert_eq!(admitted, [1, 1]);
    drop(budget);
    let resumed = reserved_budget(&dir);
    assert_eq!(resumed.totals(Task::Judgment).calls, 1);
    assert_eq!(
        tasks[..4]
            .iter()
            .map(|&t| resumed.totals(t).calls)
            .sum::<u64>(),
        1
    );
}

#[test]
fn a_reserved_slot_can_resume_while_the_other_awaits_reconciliation() {
    for (lost, free) in [
        (Task::Memory, Task::Judgment),
        (Task::Judgment, Task::World),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let open = || reserved_budget(&dir);
        let budget = open();
        drop(budget.begin(lost).unwrap());
        drop(budget);
        let resumed = open();
        assert_eq!(resumed.begin(lost).err(), Some(Deferred::Unconfirmed));
        resumed
            .begin(free)
            .unwrap()
            .finish(charge(1), Completion::Completed);
        drop(resumed);
        let replay = open();
        assert_eq!(replay.totals(free).calls, 1);
        assert_eq!(replay.begin(lost).err(), Some(Deferred::Unconfirmed));
    }
}

#[test]
fn a_receipt_after_a_crash_releases_only_its_own_reserved_slot() {
    for (first, second) in [
        (Task::Judgment, Task::Summary),
        (Task::Summary, Task::Judgment),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let open = || reserved_budget(&dir);
        let budget = open();
        let worker = budget.begin(Task::Summary).unwrap();
        let judge = budget.begin(Task::Judgment).unwrap();
        drop((judge, worker, budget));

        let recovered = open();
        for task in [first, second] {
            assert_eq!(recovered.begin(task).err(), Some(Deferred::Unconfirmed));
        }
        assert!(
            !recovered
                .reconcile(Task::Memory, charge(1), Completion::Completed)
                .unwrap()
        );
        assert!(
            recovered
                .reconcile(first, charge(1), Completion::Interrupted)
                .unwrap()
        );
        let live = recovered.begin(first).unwrap();
        assert!(
            !recovered
                .reconcile(first, charge(1), Completion::Completed)
                .unwrap()
        );
        assert_eq!(recovered.begin(second).err(), Some(Deferred::Unconfirmed));
        live.finish(charge(2), Completion::Completed);
        drop(recovered);
        let resumed = open();
        assert!(
            resumed
                .reconcile(second, charge(3), Completion::Completed)
                .unwrap()
        );
        assert_eq!(resumed.totals(first).tokens, 3);
        assert_eq!(resumed.totals(second).tokens, 3);
        resumed
            .begin(second)
            .unwrap()
            .finish(charge(1), Completion::Completed);
    }
}
