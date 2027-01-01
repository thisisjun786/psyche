// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(target_os = "linux")]

use psys::t3_worker::{Job, Outcome, T3Worker};
use psys_outlets::{store::StoreError, worker::Progress};
use psys_runtime::{Error, Stopped};
use psys_types::{Owner, SessionKey};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};
use tokio::{sync::mpsc::Receiver, time::timeout};

struct Fixture(tempfile::TempDir);

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "reader", "reviewer").unwrap(),
        name: name.into(),
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let program = root.join("t3");
        let supervisor = root.join("supervisor");
        assert!(
            std::process::Command::new("strip")
                .args([
                    "-o",
                    supervisor.to_str().unwrap(),
                    env!("CARGO_BIN_EXE_psyche")
                ])
                .status()
                .unwrap()
                .success()
        );
        fs::set_permissions(&supervisor, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            std::process::Command::new("rustc")
                .args(["--edition=2024", "tests/t3_worker/mock.rs", "-o"])
                .arg(&program)
                .status()
                .unwrap()
                .success()
        );
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.join("project")).unwrap();
        fs::write(root.join("project/private"), "private memory").unwrap();
        fs::create_dir(root.join("state")).unwrap();
        fs::set_permissions(root.join("state"), fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }

    fn worker(&self) -> T3Worker {
        let root = self.0.path();
        T3Worker::new(
            &root.join("project"),
            &root.join("supervisor"),
            &root.join("t3"),
            &root.join("state"),
        )
        .unwrap()
    }

    async fn start(&self, name: &'static str) -> (Job, Receiver<Progress>) {
        self.worker()
            .dispatch(key(name), name, move |session, task| {
                *session == key(name) && task == name
            })
            .await
            .unwrap()
    }

    fn launches(&self) -> Vec<std::path::PathBuf> {
        fs::read_dir(self.0.path().join("state"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.join("work").is_dir())
            .collect()
    }
}

#[tokio::test]
async fn a_single_approved_review_returns_verified_bytes_even_with_a_slow_reader() {
    let fixture = Fixture::new();
    let (job, mut updates) = fixture.start("review").await;
    let result = timeout(Duration::from_secs(5), job.finish())
        .await
        .unwrap()
        .unwrap();
    let first = updates.try_recv().unwrap();
    assert_eq!(first.session.owner, key("review").owner);
    assert_ne!(first.session.name, "review");
    assert_eq!(first.percent, 1);
    assert!(updates.len() < 99);
    assert_eq!(
        result,
        Outcome::Verified {
            id: first.id,
            path: "review.md".into(),
            text: "Check the empty branch.".into()
        }
    );
    assert_eq!(
        fixture.worker().recover(key("review")).await.unwrap(),
        result
    );
    assert!(!fixture.0.path().join("project/review.md").exists());
    assert_eq!(fixture.launches().len(), 1);
}

#[tokio::test]
async fn no_retry_or_success_from_another_launch_missing_changed_or_extra_files() {
    let fixture = Fixture::new();
    let tasks = [
        "wrong",
        "missing",
        "changed",
        "extra",
        "no-receipt",
        "duplicate",
        "wrong-path",
    ];
    for task in tasks {
        let (job, _) = fixture.start(task).await;
        assert_eq!(job.finish().await.unwrap(), Outcome::Unknown, "{task}");
        let worker = fixture.worker();
        assert_eq!(worker.recover(key(task)).await.unwrap(), Outcome::Unknown);
        assert!(worker.dispatch(key(task), task, |_, _| true).await.is_err());
    }
    assert_eq!(fixture.launches().len(), tasks.len());
}

#[tokio::test]
async fn cancel_waits_for_the_entire_tree_and_does_not_stop_another_session() {
    let fixture = Fixture::new();
    let (job, mut updates) = fixture.start("wait").await;
    let progress = timeout(Duration::from_secs(5), updates.recv())
        .await
        .unwrap()
        .unwrap();
    let work = fixture
        .0
        .path()
        .join("state")
        .join(progress.id)
        .join("work");
    // The worker has already written a matching file and flushed its receipt.
    // Completion still depends on the whole tree exiting successfully.
    timeout(Duration::from_secs(5), async {
        while !work.join("sent").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pids = fs::read_to_string(work.join("pids")).unwrap();
    let alive = || {
        pids.split_whitespace()
            .filter(|pid| Path::new("/proc").join(pid).exists())
            .count()
    };
    assert_eq!(alive(), 2);
    let (other, _) = fixture.start("review").await;
    assert_eq!(
        timeout(Duration::from_secs(4), job.cancel())
            .await
            .unwrap()
            .unwrap(),
        Stopped::Stopped
    );
    assert_eq!(alive(), 0);
    assert_eq!(job.finish().await.unwrap(), Outcome::Unknown);
    assert_eq!(
        fixture.worker().recover(key("wait")).await.unwrap(),
        Outcome::Unknown
    );
    assert!(matches!(
        other.finish().await.unwrap(),
        Outcome::Verified { .. }
    ));
}

#[tokio::test]
async fn unapproved_tasks_cannot_start_a_process() {
    let fixture = Fixture::new();
    let (job, _) = fixture
        .worker()
        .dispatch(key("deny"), "unapproved", |_, text| text != "unapproved")
        .await
        .unwrap();
    assert_eq!(job.finish().await.unwrap(), Outcome::Refused);
    assert!(fixture.launches().is_empty());
}

#[tokio::test]
async fn revocation_after_preparation_prevents_release() {
    let fixture = Fixture::new();
    let state = fixture.0.path().join("state");
    let (job, mut updates) = fixture
        .worker()
        .dispatch(key("revoked"), "review", move |_, _| {
            !state
                .read_dir()
                .unwrap()
                .any(|e| e.unwrap().path().join("work").exists())
        })
        .await
        .unwrap();
    assert_eq!(job.finish().await.unwrap(), Outcome::Refused);
    assert!(updates.try_recv().is_err());
    let launches = fixture.launches();
    assert_eq!(launches.len(), 1);
    assert!(
        launches[0]
            .join("work")
            .read_dir()
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn rejects_executable_or_state_inside_the_project_even_through_aliases() {
    let fixture = Fixture::new();
    let root = fixture.0.path();
    let project = root.join("project");
    for name in ["supervisor", "t3", "state"] {
        fs::rename(root.join(name), project.join(name)).unwrap();
        std::os::unix::fs::symlink(project.join(name), root.join(name)).unwrap();
        assert!(
            T3Worker::new(
                &project,
                &root.join("supervisor"),
                &root.join("t3"),
                &root.join("state"),
            )
            .is_err()
        );
        fs::remove_file(root.join(name)).unwrap();
        fs::rename(project.join(name), root.join(name)).unwrap();
    }
}

#[tokio::test]
async fn missing_termination_proof_keeps_stop_unconfirmed() {
    let fixture = Fixture::new();
    let (job, mut updates) = fixture.start("wait").await;
    let progress = timeout(Duration::from_secs(5), updates.recv())
        .await
        .unwrap()
        .unwrap();
    // Simulate storage failure at the supervisor's exclusive proof write.
    fs::create_dir(
        fixture
            .0
            .path()
            .join("state")
            .join(progress.id)
            .join("gone"),
    )
    .unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(5), job.cancel())
            .await
            .unwrap()
            .unwrap(),
        Stopped::StillRunning(_)
    ));
}

#[tokio::test]
async fn reopening_an_interrupted_review_does_not_release_it_again() {
    let fixture = Fixture::new();
    let (job, mut updates) = fixture.start("wait").await;
    let update = timeout(Duration::from_secs(5), updates.recv())
        .await
        .unwrap()
        .unwrap();
    drop(job);
    let proof = fixture.0.path().join("state").join(update.id).join("gone");
    let worker = fixture.worker();
    // The supervisor can finish before the old session releases its writer.
    let result = timeout(Duration::from_secs(5), async {
        loop {
            if proof.is_file() {
                match worker.recover(key("wait")).await {
                    Err(Error::Store(StoreError::Taken)) => {}
                    other => break other,
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, Outcome::Unknown);
    assert_eq!(fixture.launches().len(), 1);
}

#[tokio::test]
async fn coding_returns_a_verified_patch_without_applying_it_to_the_project() {
    let fixture = Fixture::new();
    let worker = fixture.worker().for_patch();
    let (job, _) = worker
        .dispatch(key("coding"), "patch", |_, s| s == "patch")
        .await
        .unwrap();
    let outcome = job.finish().await.unwrap();
    assert!(
        matches!(&outcome,Outcome::Verified{path,text,..} if path=="change.diff" && text.starts_with("--- a/"))
    );
    assert_eq!(worker.recover(key("coding")).await.unwrap(), outcome);
    assert!(matches!(
        fixture.worker().recover(key("coding")).await,
        Err(Error::Setting("tools"))
    ));
    let project = fixture.0.path().join("project");
    assert!(!project.join("change.diff").exists());
    // The host applies what came back as an act of its own.
    fs::write(project.join("file"), "before\n").unwrap();
    let Outcome::Verified { text, .. } = outcome else {
        unreachable!()
    };
    let patch = fixture.0.path().join("returned.diff");
    fs::write(&patch, text).unwrap();
    let applied = std::process::Command::new("git")
        .current_dir(&project)
        .arg("apply")
        .arg(&patch)
        .status()
        .unwrap();
    assert!(applied.success());
    assert_eq!(fs::read_to_string(project.join("file")).unwrap(), "after\n");
}

#[tokio::test]
async fn a_patch_whose_receipt_does_not_match_is_never_accepted() {
    let fixture = Fixture::new();
    let worker = fixture.worker().for_patch();
    // Another launch, other bytes, no file, and the name of a report.
    let tasks = [
        "patch-wrong",
        "patch-changed",
        "patch-missing",
        "patch-report",
    ];
    for task in tasks {
        let (job, _) = worker
            .dispatch(key(task), task, move |_, text| text == task)
            .await
            .unwrap();
        assert_eq!(job.finish().await.unwrap(), Outcome::Unknown, "{task}");
        assert_eq!(worker.recover(key(task)).await.unwrap(), Outcome::Unknown);
    }
    assert_eq!(fixture.launches().len(), tasks.len());
}

#[tokio::test]
async fn stopping_a_patch_ends_a_helper_that_left_its_session() {
    let fixture = Fixture::new();
    let worker = fixture.worker().for_patch();
    let (job, mut updates) = worker
        .dispatch(key("patch"), "patch-wait", |_, text| text == "patch-wait")
        .await
        .unwrap();
    let progress = timeout(Duration::from_secs(5), updates.recv())
        .await
        .unwrap()
        .unwrap();
    let state = fixture.0.path().join("state").join(progress.id);
    let work = state.join("work");
    timeout(Duration::from_secs(5), async {
        while !work.join("sent").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pids = ["pids", "detached"].map(|name| fs::read_to_string(work.join(name)).unwrap());
    let alive = || {
        pids.iter()
            .flat_map(|pids| pids.split_whitespace())
            .filter(|pid| Path::new("/proc").join(pid).exists())
            .count()
    };
    assert_eq!(alive(), 3);
    assert_eq!(
        timeout(Duration::from_secs(5), job.cancel())
            .await
            .unwrap()
            .unwrap(),
        Stopped::Stopped
    );
    // The stop is confirmed only after the last of them is gone.
    assert_eq!(alive(), 0);
    assert!(state.join("gone").is_file());
    assert_eq!(job.finish().await.unwrap(), Outcome::Unknown);
}

#[tokio::test]
async fn oversized_frames_are_rejected_before_reserving_the_session_key() {
    let fixture = Fixture::new();
    let worker = fixture.worker();
    let prefix = "boundary:";
    let frame = serde_json::json!({
        "jsonrpc":"2.0", "id":"0".repeat(32), "method":"session/prompt",
        "params":{"task":prefix,"outputs":["review.md"]}
    });
    let exact = format!("{prefix}{}", "x".repeat(4095 - frame.to_string().len()));
    for task in [
        format!("{exact}x"),
        "x".repeat(4096),
        "a\"".repeat(1500),
        "a\n".repeat(1500),
    ] {
        assert!(matches!(
            worker.dispatch(key("size"), &task, |_, _| true).await,
            Err(Error::Invalid(_))
        ));
    }
    // The longer patch filename alone puts this request over the limit.
    assert!(matches!(
        fixture
            .worker()
            .for_patch()
            .dispatch(key("size"), &exact, |_, _| true)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(fixture.launches().is_empty());
    let (job, _) = worker
        .dispatch(key("size"), &exact, |_, _| true)
        .await
        .unwrap();
    assert!(matches!(
        job.finish().await.unwrap(),
        Outcome::Verified { .. }
    ));
}
