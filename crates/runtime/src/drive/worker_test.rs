// SPDX-License-Identifier: AGPL-3.0-only
//! Model-free worker conformance checks. Use a fresh directory and finite
//! synthetic material. The factory must reconstruct the same worker each time.
use super::{Disposition, DriverSeat, seat::FileSeat};
use psyche_outlets::{
    At, Json, Owner,
    commit::{Claimed, Commit, Committed, Proposal, RecordReader, Step},
    run::{Asked, Private, Runs, Todo, Worker},
};
use std::{
    collections::BTreeSet,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::Arc,
};

pub type Make<'a> = &'a dyn Fn(Arc<FileSeat>) -> Box<dyn Worker>;

fn step(todo: &Todo) -> &Step {
    match todo {
        Todo::Ask(s, _) | Todo::Ready(s, _) => s,
    }
}

fn belongs(todo: &Todo, owner: &Owner) -> bool {
    step(todo).owner == *owner
        && match todo {
            Todo::Ask(_, runs) => runs.iter().all(|run| run.owner == *owner),
            Todo::Ready(..) => true,
        }
}

fn same_request(first: &Todo, second: &Todo) -> bool {
    match (first, second) {
        (Todo::Ask(_, a), Todo::Ask(_, b)) => a == b,
        (Todo::Ready(_, a), Todo::Ready(_, b)) => a == b,
        _ => false,
    }
}

fn check_run(worker: &dyn Worker, step: &Step, run: &Private, bad: &mut BTreeSet<String>) {
    if run.limits.ms == 0
        || run.limits.turns == 0
        || run.shape.tries == 0
        || run.model.trim().is_empty()
        || run.lane.0.trim().is_empty()
    {
        bad.insert("a run without a limit, a model or a lane".into());
    }
    if serde_json::from_str::<serde_json::Value>(&run.shape.schema.0).is_err() {
        bad.insert("schema is not JSON".into());
    }
    if run.lane.0.contains(&step.key.0) || run.instructions.contains(&step.key.0) {
        bad.insert("the step's own key in the shared front".into());
    }
    let mut current = run.clone();
    // Strict byte reduction gives a finite bound, even for a faulty worker.
    while let Some(smaller) = worker.shorter(step, &current) {
        if smaller.input.len() >= current.input.len()
            || smaller.instructions != run.instructions
            || smaller.owner != run.owner
            || smaller.lane != run.lane
            || smaller.model != run.model
            || smaller.shape != run.shape
            || smaller.looks != run.looks
        {
            bad.insert("shorter is not shorter, or changes the front".into());
            break;
        }
        current = smaller;
    }
}

fn check_read(worker: &dyn Worker, step: &Step, runs: &Runs, bad: &mut BTreeSet<String>) {
    for raw in [
        None,
        Some("null"),
        Some("[]"),
        Some("7"),
        Some("\"words\""),
        Some("{\"unknown\":true}"),
        Some("{"),
        Some(""),
    ] {
        let answer = raw.map(|text| Json(text.into()));
        let asked: Vec<_> = answer
            .iter()
            .flat_map(|answer| runs.iter().map(move |run| Asked { run, answer }))
            .collect();
        match catch_unwind(AssertUnwindSafe(|| worker.read(step, &asked))) {
            Ok(Err(_)) => {}
            Ok(Ok(_)) => {
                bad.insert(raw.map_or_else(
                    || "read accepts no answer".into(),
                    |text| format!("read accepts {text:?}"),
                ));
            }
            Err(_) => {
                bad.insert(
                    if raw.is_none() {
                        "read panics on no answer"
                    } else {
                        "read panics"
                    }
                    .into(),
                );
            }
        }
    }
}

fn sound(proposal: &Proposal) -> bool {
    !proposal.kind.trim().is_empty()
        && serde_json::from_str::<serde_json::Value>(&proposal.body.0).is_ok()
}

/// Return the violated rules and the number of steps that asked for a model.
/// Assert both an empty list and the expected work for the fixture. Inputs
/// should require structured answers and use distinctive step keys.
///
/// Reopen the seat between wakes. Commit ready proposals and exercise the
/// give-up path for every question. Explicitly resume after three give-ups
/// so the check can cover all the material without inventing a model answer.
pub async fn broken(
    dir: &Path,
    make: Make<'_>,
    owner: &Owner,
    now: At,
    steps: usize,
) -> (Vec<String>, usize) {
    let open = || Arc::new(FileSeat::open(dir.join("seat")).expect("open test seat"));
    let name = make(open()).name().to_owned();
    if name.trim().is_empty() || name.trim() != name {
        return (vec!["invalid worker name".into()], 0);
    }
    open().start(&name).await.expect("start test worker");
    let mut bad = BTreeSet::new();
    let other = Owner::new("worker-test", "other", owner.agent()).unwrap();
    let stranger = if other == *owner {
        Owner::new("worker-test", "another", owner.agent()).unwrap()
    } else {
        other
    };
    if let Ok(Some(todo)) = make(open()).next(&stranger, now).await
        && !belongs(&todo, &stranger)
    {
        bad.insert("answers one owner with another's step".into());
    }
    let mut keys = BTreeSet::new();
    let mut asked = 0;
    for n in 0..=steps {
        let seat = open();
        let worker = make(seat.clone());
        if worker.name() != name {
            bad.insert("worker name changed".into());
            break;
        }
        let before = seat
            .done(&name, owner, 0, steps.saturating_add(1))
            .await
            .unwrap();
        let first = worker.next(owner, now).await;
        let second = make(open()).next(owner, now).await;
        if seat
            .done(&name, owner, 0, steps.saturating_add(1))
            .await
            .unwrap()
            != before
        {
            bad.insert("next commits".into());
            break;
        }
        let todo = match first {
            Ok(Some(todo)) => todo,
            Ok(None) => {
                if !matches!(second, Ok(None)) {
                    bad.insert("quiet is not stable".into());
                }
                break;
            }
            Err(error) => {
                bad.insert(format!("next failed: {}", error.0));
                break;
            }
        };
        if n == steps {
            bad.insert("does not come to an end".into());
            break;
        }
        let current = step(&todo);
        if !belongs(&todo, owner) || current.engine != name {
            bad.insert("wrong engine or owner".into());
            break;
        }
        match second {
            Ok(Some(ref other)) if step(other) == current => {
                if !same_request(&todo, other) {
                    bad.insert("another request after a restart".into());
                }
            }
            _ => {
                bad.insert("another step after a restart".into());
            }
        }
        if !keys.insert(current.key.0.clone()) {
            bad.insert("a finished key again".into());
            break;
        }
        let (proposals, how) = match &todo {
            Todo::Ready(_, proposals) => (proposals.clone(), Disposition::Ready),
            Todo::Ask(_, runs) => {
                asked += 1;
                for run in runs.iter() {
                    check_run(worker.as_ref(), current, run, &mut bad);
                }
                check_read(worker.as_ref(), current, runs, &mut bad);
                (worker.give_up(current), Disposition::GiveUp)
            }
        };
        if !proposals.iter().all(sound) {
            bad.insert(
                if how == Disposition::Ready {
                    "unsound ready proposal"
                } else {
                    "unsound give_up"
                }
                .into(),
            );
            break;
        }
        let Claimed::Yours(claim) = seat.claim(current.clone(), now, 1000, 3).await.unwrap() else {
            bad.insert("cannot claim its step".into());
            break;
        };
        let result = seat.finish_step(claim, proposals, how).await.unwrap();
        if !matches!(result, Committed::Written(_)) {
            bad.insert(format!("the seat refuses its own proposal: {result:?}"));
            break;
        }
        if seat.halted(&name, owner).await.unwrap().is_some() {
            seat.resume(&name, owner).await.unwrap();
        }
    }
    (bad.into_iter().collect(), asked)
}
