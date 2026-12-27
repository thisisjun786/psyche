// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_core::{
    completion::{Dispatch, Goal, Outcome, Part, Progress, Receipt, Records, Status, Step, Task},
    live::App,
};
use psyche_types::Cancel;
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::{sync::Barrier, time::timeout};

async fn records(dir: &Path) -> Records {
    App::default()
        .work_records(&dir.join("sessions"))
        .await
        .unwrap()
}

// Each invocation reopens the application's real record store.
async fn reopen<F: Future<Output = Outcome> + Send + 'static>(
    dir: &Path,
    goal: Goal,
    worker: impl FnMut(Task) -> F,
    lookup: impl FnMut(&Dispatch) -> Option<Receipt>,
) -> Result<Progress, &'static str> {
    records(dir)
        .await
        .orchestrate("proof", dir, goal, Cancel::default(), worker, lookup)
        .await
}

fn reviews() -> Goal {
    Goal::report(
        "report",
        vec![Step::value("left", "A"), Step::value("right", "B")],
    )
}

fn produce(task: Task) -> Outcome {
    let bytes = match task.id.as_str() {
        "left" => b"A".to_vec(),
        "right" => b"B".to_vec(),
        "report" => {
            assert_eq!(task.inputs["left"], b"A");
            assert_eq!(task.inputs["right"], b"B");
            [
                task.inputs["left"].as_slice(),
                task.inputs["right"].as_slice(),
            ]
            .concat()
        }
        _ => panic!("unexpected task"),
    };
    fs::write(task.output, bytes).unwrap();
    Outcome::Done
}

#[tokio::test]
async fn reviews_overlap_and_the_report_gets_both_checked_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let records = records(dir.path()).await;
    let both = Arc::new(Barrier::new(2));
    let mut starts = vec![];
    let mut goal = reviews();
    goal.steps.rotate_right(1); // Deliberately put the consumer first.
    let run = records.orchestrate(
        "proof",
        dir.path(),
        goal,
        Cancel::default(),
        |task| {
            starts.push(task.id.clone());
            let both = both.clone();
            async move {
                if task.id != "report" {
                    both.wait().await;
                }
                produce(task)
            }
        },
        |_| None,
    );
    let report = timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
    assert!(report.complete());
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[2], "report");
    assert_eq!(fs::read(report.path("report").unwrap()).unwrap(), b"AB");
}

#[tokio::test]
async fn failure_and_stop_block_consumers_and_only_unfinished_steps_run_after_reopen() {
    for outcome in [Outcome::Failed, Outcome::Stopped] {
        let dir = tempfile::tempdir().unwrap();
        let first = reopen(
            dir.path(),
            reviews(),
            |task| async move {
                if task.id == "right" {
                    fs::write(task.output, "B").unwrap();
                    return outcome;
                }
                assert_eq!(task.id, "left");
                produce(task)
            },
            |_| None,
        )
        .await
        .unwrap();
        assert!(!first.complete());
        assert_eq!(first.states["report"], Status::Blocked);
        assert_eq!(
            first.states["right"],
            if outcome == Outcome::Failed {
                Status::Failed
            } else {
                Status::Stopped
            }
        );
        let saved = first.path("left").unwrap();
        let mut starts = vec![];
        let resumed = reopen(
            dir.path(),
            reviews(),
            |task| {
                starts.push(task.id.clone());
                async move { produce(task) }
            },
            |_| None,
        )
        .await
        .unwrap();
        assert!(resumed.complete());
        assert_eq!(starts, ["right", "report"]);
        assert_eq!(resumed.path("left").unwrap(), saved);
    }
}

#[tokio::test]
async fn success_without_matching_bytes_never_opens_the_consumer() {
    for contents in [None, Some("wrong")] {
        let dir = tempfile::tempdir().unwrap();
        let report = reopen(
            dir.path(),
            reviews(),
            |task| async move {
                if task.id == "right" {
                    if let Some(bytes) = contents {
                        fs::write(task.output, bytes).unwrap();
                    }
                    return Outcome::Done;
                }
                assert_eq!(task.id, "left");
                produce(task)
            },
            |_| None,
        )
        .await
        .unwrap();
        assert!(!report.complete());
        assert_eq!(report.states["right"], Status::Invalid);
        assert_eq!(report.states["report"], Status::Blocked);
        assert!(report.path("report").is_none());
    }
}

#[tokio::test]
async fn stop_is_delivered_to_running_workers_and_waits_for_their_exit() {
    let dir = tempfile::tempdir().unwrap();
    let records = records(dir.path()).await;
    let stop = Cancel::default();
    let started = Arc::new(Barrier::new(3));
    let (tx, mut ended) = tokio::sync::mpsc::unbounded_channel();
    let run = records.orchestrate(
        "proof",
        dir.path(),
        reviews(),
        stop.clone(),
        |task| {
            assert_ne!(task.id, "report");
            let barrier = started.clone();
            let tx = tx.clone();
            async move {
                barrier.wait().await;
                task.cancel.cancelled().await;
                tokio::task::yield_now().await;
                tx.send(task.id).unwrap();
                Outcome::Stopped
            }
        },
        |_| None,
    );
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(run, async {
            started.wait().await;
            stop.cancel();
        })
    })
    .await
    .unwrap();
    let report = result.unwrap();
    assert_ne!(ended.try_recv().unwrap(), ended.try_recv().unwrap());
    assert_eq!(report.states["report"], Status::Blocked);
    assert!(!report.complete());
}

fn mailing() -> Goal {
    let mut goal = reviews();
    goal.steps[0].send_to = Some("editor".into());
    goal
}

fn delivered(dispatch: &Dispatch) -> Receipt {
    Receipt {
        dispatch: dispatch.clone(),
        confirmation: "received-1".into(),
    }
}

#[tokio::test]
async fn an_uncertain_delivery_only_queries_the_same_dispatch_until_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let pending = reopen(
        dir.path(),
        mailing(),
        |task| async move {
            assert_ne!(task.id, "report");
            produce(task)
        },
        |_| None,
    )
    .await
    .unwrap();
    let Status::Pending(dispatch) = &pending.states["left"] else {
        panic!()
    };
    assert_eq!(pending.states["report"], Status::Blocked);
    for confirmation in [None, Some(""), Some("wrong destination")] {
        let again = reopen(
            dir.path(),
            mailing(),
            |_| async { panic!("replayed or continued") },
            |query| {
                assert_eq!(query, dispatch);
                let mut receipt = delivered(query);
                if confirmation?.is_empty() {
                    receipt.confirmation.clear();
                } else {
                    receipt.dispatch.destination = "elsewhere".into();
                }
                Some(receipt)
            },
        )
        .await
        .unwrap();
        assert!(!again.complete());
        assert_eq!(again.states["left"], pending.states["left"]);
    }
    let finished = reopen(
        dir.path(),
        mailing(),
        |task| async move {
            assert_eq!(task.id, "report");
            produce(task)
        },
        |query| {
            assert_eq!(query, dispatch);
            Some(delivered(query))
        },
    )
    .await
    .unwrap();
    assert!(finished.complete());
}

#[tokio::test]
async fn changed_evidence_is_not_reused_and_a_work_id_cannot_change_its_goal() {
    let dir = tempfile::tempdir().unwrap();
    let first = reopen(
        dir.path(),
        reviews(),
        |task| async move { produce(task) },
        |_| None,
    )
    .await
    .unwrap();
    fs::write(first.path("left").unwrap(), "X").unwrap();
    let mut starts = vec![];
    let next = reopen(
        dir.path(),
        reviews(),
        |task| {
            starts.push(task.id.clone());
            async move { Outcome::Done }
        },
        |_| None,
    )
    .await
    .unwrap();
    assert!(!next.complete());
    assert_eq!(next.states["report"], Status::Blocked);
    assert_eq!(starts, ["left"]);
    assert!(
        reopen(dir.path(), mailing(), |_| async { panic!() }, |_| None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reject_unknown_duplicate_or_cyclic_inputs_before_any_work() {
    let mut unknown = reviews();
    unknown.steps.pop();
    unknown.steps[1].requires = vec!["missing".into()];
    unknown.steps[1].parts = vec![Part::Use("missing".into())];
    let mut duplicate = reviews();
    duplicate.steps.push(Step::value("left", "C"));
    let mut cycle = reviews();
    cycle.steps[0].requires = vec!["report".into()];
    cycle.steps[0].parts = vec![Part::Use("report".into())];
    for goal in [unknown, duplicate, cycle] {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            reopen(dir.path(), goal, |_| async { panic!() }, |_| None)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn a_second_driver_cannot_repeat_a_running_review() {
    let dir = tempfile::tempdir().unwrap();
    let records = records(dir.path()).await;
    let pause = Arc::new(Barrier::new(2));
    let first = records.orchestrate(
        "proof",
        dir.path(),
        reviews(),
        Cancel::default(),
        |task| {
            let pause = pause.clone();
            async move {
                if task.id == "left" {
                    pause.wait().await;
                    pause.wait().await;
                }
                produce(task)
            }
        },
        |_| None,
    );
    let second = async {
        pause.wait().await;
        let result = records
            .orchestrate(
                "proof",
                dir.path(),
                reviews(),
                Cancel::default(),
                |_| async { panic!("duplicated a worker") },
                |_| None,
            )
            .await;
        assert!(result.is_err());
        pause.wait().await;
    };
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(first, second)
    })
    .await
    .unwrap();
    assert!(result.unwrap().complete());
}

#[tokio::test]
async fn changing_a_prerequisite_during_lookup_prevents_starting_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let records = records(dir.path()).await;
    let first = records
        .orchestrate(
            "proof",
            dir.path(),
            mailing(),
            Cancel::default(),
            |task| async move { produce(task) },
            |_| None,
        )
        .await
        .unwrap();
    let mut started = vec![];
    let result = records
        .orchestrate(
            "proof",
            dir.path(),
            mailing(),
            Cancel::default(),
            |task| {
                started.push(task.id.clone());
                async move { produce(task) }
            },
            |query| {
                fs::write(first.path("left").unwrap(), "X").unwrap();
                Some(delivered(query))
            },
        )
        .await;
    assert!(result.is_err());
    assert!(started.is_empty());

    // A broken local copy cannot authorize a second attempt at delivery.
    let after = records
        .orchestrate(
            "proof",
            dir.path(),
            mailing(),
            Cancel::default(),
            |_| async { panic!("repeated a pending delivery") },
            |_| None,
        )
        .await
        .unwrap();
    assert_eq!(after.states["left"], Status::Invalid);
    assert_eq!(after.states["report"], Status::Blocked);
}

#[tokio::test]
async fn a_ready_merge_checks_its_own_bytes_while_an_unrelated_worker_is_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let mut goal = reviews();
    goal.steps.push(Step::value("independent", "C"));
    let barrier = Arc::new(Barrier::new(2));
    let records = records(dir.path()).await;
    let run = records.orchestrate(
        "proof",
        dir.path(),
        goal,
        Cancel::default(),
        |task| {
            let barrier = barrier.clone();
            async move {
                if task.id == "independent" {
                    barrier.wait().await;
                    return Outcome::Failed;
                }
                if task.id == "report" {
                    barrier.wait().await;
                    fs::write(task.output, "BA").unwrap();
                    return Outcome::Done;
                }
                produce(task)
            }
        },
        |_| None,
    );
    let result = timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
    assert_eq!(result.states["independent"], Status::Failed);
    assert_eq!(result.states["report"], Status::Invalid);
    assert!(result.path("report").is_none());
}

fn chained_delivery() -> Goal {
    let mut goal = Goal::report("proof", vec![Step::value("source", "A")]);
    goal.steps[1].send_to = Some("editor".into());
    goal.steps.push(Step {
        id: "archive".into(),
        requires: vec!["proof".into()],
        parts: vec![Part::Use("proof".into())],
        send_to: None,
    });
    goal
}

async fn copy(task: Task) -> Outcome {
    fs::write(task.output, "A").unwrap();
    Outcome::Done
}

#[tokio::test]
async fn a_missing_ancestor_blocks_start_and_publication_even_if_the_direct_input_matches() {
    for during_lookup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let first = reopen(dir.path(), chained_delivery(), copy, |_| None)
            .await
            .unwrap();
        let source = first.path("source").unwrap();
        let mut started = vec![];
        let result = reopen(
            dir.path(),
            chained_delivery(),
            |task| {
                started.push(task.id.clone());
                if !during_lookup {
                    fs::remove_file(source).unwrap();
                }
                copy(task)
            },
            |query| {
                if during_lookup {
                    fs::remove_file(source).unwrap();
                }
                Some(delivered(query))
            },
        )
        .await;
        assert!(result.is_err());
        if during_lookup {
            assert!(started.is_empty());
        } else {
            assert_eq!(started, ["archive"]);
        }
        fs::write(source, "A").unwrap();
        // No archive produced from invalid evidence may survive a reopen.
        let mut resumed = vec![];
        let report = reopen(
            dir.path(),
            chained_delivery(),
            |task| {
                resumed.push(task.id.clone());
                copy(task)
            },
            |query| Some(delivered(query)),
        )
        .await
        .unwrap();
        assert_eq!(resumed, ["archive"]);
        assert!(report.complete());
    }
}

#[tokio::test]
async fn stopping_during_the_last_lookup_preserves_the_file_without_claiming_completion() {
    let dir = tempfile::tempdir().unwrap();
    let records = records(dir.path()).await;
    let goal = || {
        let mut review = Step::value("left", "A");
        review.send_to = Some("editor".into());
        Goal {
            steps: vec![review],
        }
    };
    let cancel = Cancel::default();
    let stopped = records
        .orchestrate("proof", dir.path(), goal(), cancel.clone(), copy, |query| {
            cancel.cancel();
            Some(delivered(query))
        })
        .await
        .unwrap();
    assert!(!stopped.complete());
    assert_eq!(stopped.states["left"], Status::Stopped);
    let finished = reopen(
        dir.path(),
        goal(),
        |_| async { panic!("replayed") },
        |query| Some(delivered(query)),
    )
    .await
    .unwrap();
    assert!(finished.complete());
    assert_eq!(finished.path("left"), stopped.path("left"));
}
