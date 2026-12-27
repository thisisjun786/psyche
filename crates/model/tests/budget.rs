// SPDX-License-Identifier: MIT
use psyche_model::budget::{Budget, Charge, Completion, Deferred, Limits, Task};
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
        budget.begin(Task::Memory).unwrap().finish(
            Charge {
                cost_micros: cost,
                ..charge(1)
            },
            Completion::Failed,
        );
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
