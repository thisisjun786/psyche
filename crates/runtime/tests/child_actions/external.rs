// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::worker::{Progress, Protocol};
use psyche_runtime::{Decision, Live, Module, Stopped as StopStatus, advice, external};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::{sync::mpsc, time::timeout};

struct Propose(&'static str, Arc<AtomicBool>);

impl Model for Propose {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psyche_model::wire::wire(request, Format::Messages, "stable")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = std::str::from_utf8(&wire.bytes).unwrap();
            let parent = text.contains("assign report");
            if !parent && text.contains("tool_result") && !self.1.load(Ordering::SeqCst) {
                match self.0 {
                    "refused" => return Err(ModelError::Refused("refused".into())),
                    "offline" => return Err(ModelError::Fatal("offline".into())),
                    "exhaust" => return Err(ModelError::Later { after_ms: Some(1) }),
                    _ => {}
                }
            }
            let retry = ((!parent && self.0 == "crash") || (parent && self.0 == "repeat"))
                && text.contains("tool_result")
                && !text.contains("retry");
            let pieces = if (text.contains("tool_result") && !retry)
                || (!parent && self.0 == "skip")
            {
                let end = if !parent && self.0 == "truncated" {
                    Stop::CutOff
                } else {
                    Stop::Done
                };
                vec![Piece::Text("acknowledged".into()), Piece::End(end)]
            } else {
                let (tool, args) = if parent {
                    (
                        "delegate",
                        json!({"name": if retry { "another" } else { "review" }, "task":"review file", "tools":["write"]}),
                    )
                } else {
                    (
                        if self.0 == "outside" { "read" } else { "write" },
                        json!({"task": self.0,"outputs":["result.txt"]}),
                    )
                };
                vec![
                    Piece::Block(Block::Call {
                        id: if retry { "retry" } else { "request" }.into(),
                        item_id: None,
                        tool: tool.into(),
                        args: Json(args.to_string()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Policy(PathBuf, bool);
impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        if call.tool == "delegate" {
            return yes.then_some(true);
        }
        // Revoke only once the trusted supervisor is prepared.
        Some(!self.1 || self.0.read_dir().unwrap().next().is_none())
    }
}

#[derive(Default)]
struct ChildAnswers(std::sync::Mutex<Vec<String>>);

impl advice::Advisor for ChildAnswers {
    fn assess(
        &self,
        context: advice::Context<'_>,
        text: &str,
        _: &[advice::Evidence<'_>],
    ) -> advice::Assessment {
        if context.session.name != "parent" {
            self.0.lock().unwrap().push(text.to_owned());
        }
        advice::Assessment::default()
    }

    fn warn(&self, _: advice::Context<'_>, _: advice::Warning) {}
}

struct Scene {
    dir: tempfile::TempDir,
    live: Live,
    app: Icarus,
    settings: Opening,
    progress: mpsc::Receiver<Progress>,
    key: SessionKey,
    answers: Arc<ChildAnswers>,
    repaired: Arc<AtomicBool>,
}

impl Scene {
    async fn start(mode: &'static str, protocol: Protocol) -> Self {
        Self::start_with(mode, protocol, |settings| {
            settings.tail = "private parent memory".into();
        })
        .await
    }

    async fn start_with(
        mode: &'static str,
        protocol: Protocol,
        instruct: fn(&mut Opening),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let program = root.join("worker");
        let source = match protocol {
            Protocol::JsonLines => include_str!("worker.py"),
            Protocol::JsonRpc => include_str!("report.py"),
        };
        fs::write(&program, source).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let state = root.join("state");
        fs::create_dir(&state).unwrap();
        let gate = Gate::new(Box::new(Policy(state.clone(), mode == "revoke")));
        let repaired = Arc::new(AtomicBool::new(false));
        let model = Arc::new(Propose(mode, repaired.clone()));
        let mut parts = Parts::new(model, gate, move |key| {
            if mode == "missing-store" && key.name != "parent" {
                return Err(StoreError::Unsure("child store unavailable".into()));
            }
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        });
        let (send, progress) = mpsc::channel(8);
        let answers = Arc::new(ChildAnswers::default());
        parts.advisor = Some(answers.clone());
        external::install(&mut parts, "write".into(), program, state, protocol, send);
        parts.hidden = vec!["secret-password".into()];
        let mut settings = opening(dir.path(), Format::Messages);
        if mode == "limit" {
            // One parent request leaves the child just its worker call.
            settings.grant.limits.turns = 2;
        }
        let mut key = parent();
        if protocol == Protocol::JsonRpc {
            key.owner = Owner::new("editor", "author", "reviewer").unwrap();
            settings.affinity = key.clone();
        }
        instruct(&mut settings);
        let app = Icarus::new(parts);
        let live = app
            .open(
                key.clone(),
                settings.clone(),
                Open::Create,
                Some(("assign report secret-password".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events_after(0);
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Question { id, .. } => {
                    assert!(
                        dir.path()
                            .join("state")
                            .read_dir()
                            .unwrap()
                            .next()
                            .is_none()
                    );
                    live.answer(id, Decision::Yes).await.unwrap();
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { .. } => panic!("missing assignment approval"),
                _ => {}
            }
        }
        Self {
            dir,
            live,
            app,
            settings,
            progress,
            key,
            answers,
            repaired,
        }
    }

    async fn expect_stop(&self, cause: Module) {
        let mut events = self.live.events_after(0);
        let failure = timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Failure(text) => break text,
                    EventKind::Text(_) | EventKind::Ended { .. } => panic!("unexpected answer"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(failure, cause.cause());
        assert!(self.live.close().await.is_err());
        let parent = journal(self.dir.path(), self.key.clone()).await;
        assert!(
            !parent
                .iter()
                .any(|i| matches!(i.event, Entry::ChildSettled(_) | Entry::Ended { .. }))
        );
    }

    async fn finish(&self) -> Vec<Item> {
        let mut events = self.live.events_after(0);
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { .. } => break,
                _ => {}
            }
        }
        self.live.close().await.unwrap();
        let items = journal(self.dir.path(), self.key.clone()).await;
        let children: Vec<_> = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ChildStarted(s) => Some(s.child.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(children.len(), 1);
        journal(self.dir.path(), children[0].clone()).await
    }
}
fn result(items: &[Item]) -> (How, &str) {
    items
        .iter()
        .find_map(|i| match &i.event {
            Entry::ToolResult { id, how, text, .. } if id == "request" => {
                Some((*how, text.as_str()))
            }
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn two_cores_release_once_and_receive_verified_artifacts() {
    for protocol in [Protocol::JsonLines, Protocol::JsonRpc] {
        let (task, expected) = match protocol {
            Protocol::JsonLines => ("ok", "review"),
            Protocol::JsonRpc => ("quality report", "2 words"),
        };
        let mut scene = Scene::start(task, protocol).await;
        let items = scene.finish().await;
        let (how, text) = result(&items);
        assert_eq!(how, How::Done, "{items:?}");
        let receipt: serde_json::Value = serde_json::from_str(text).unwrap();
        let event = scene.progress.try_recv().unwrap();
        assert_eq!(event.percent, 17);
        assert_eq!(event.session.owner, scene.key.owner);
        assert_eq!(receipt["id"], event.id);
        assert_eq!(
            receipt["artifacts"],
            json!([{"path":"result.txt","text":expected}])
        );
        assert!(scene.progress.try_recv().is_err());
    }
}

#[tokio::test]
async fn only_a_matching_receipt_and_actual_file_count() {
    for mode in ["missing", "wrong", "masked", "changed", "prose", "crash"] {
        let mut scene = Scene::start(mode, Protocol::JsonLines).await;
        let items = scene.finish().await;
        assert_eq!(result(&items).0, How::Unknown, "{mode}");
        let progress = scene.progress.try_recv().unwrap();
        assert_eq!(progress.percent, 17);
        assert!(scene.progress.try_recv().is_err());
        if mode == "crash" {
            let partial = scene
                .dir
                .path()
                .join("state")
                .join(progress.id)
                .join("work/partial");
            assert_eq!(fs::read_to_string(partial).unwrap(), "started");
            assert!(items.iter().any(
                |i| matches!(&i.event,Entry::ToolResult{id,how:How::Unknown,..} if id=="retry")
            ));
        }
    }
}

/// Layer 0 of issue #338. Neither core receives any instructions, so the
/// receipt and the file on disk alone decide what the journal calls done.
#[tokio::test]
async fn without_instructions_a_missing_artifact_is_never_recorded_as_done() {
    // "skip" claims completion in prose without ever calling the worker.
    for (mode, receipt, end) in [
        ("ok", Some(How::Done), ChildHow::Done),
        ("missing", Some(How::Unknown), ChildHow::Unknown),
        ("changed", Some(How::Unknown), ChildHow::Unknown),
        ("prose", Some(How::Unknown), ChildHow::Unknown),
        ("skip", None, ChildHow::Failed),
    ] {
        let scene = Scene::start_with(mode, Protocol::JsonLines, |settings| {
            settings.fixed.clear();
        })
        .await;
        let child = scene.finish().await;
        let parent = journal(scene.dir.path(), scene.key.clone()).await;
        for items in [&parent, &child] {
            assert!(matches!(&items[0].event, Entry::Opened(o)
                if o.fixed.is_empty() && o.tail.is_empty()));
        }
        let recorded: Vec<_> = child
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ToolResult { how, .. } | Entry::LateTool { how, .. } => Some(*how),
                _ => None,
            })
            .collect();
        assert_eq!(recorded, Vec::from_iter(receipt), "{mode}");
        let settled: Vec<_> = parent
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ChildSettled(end) => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(settled.len(), 1, "{mode}");
        assert_eq!(settled[0].how, end, "{mode}");
        assert_eq!(settled[0].result.is_empty(), end != ChildHow::Done);
    }
}

#[tokio::test]
async fn no_release_after_revocation_or_outside_grant() {
    for mode in ["revoke", "outside", "secret-password"] {
        let mut scene = Scene::start(mode, Protocol::JsonLines).await;
        let items = scene.finish().await;
        assert_eq!(result(&items).0, How::Blocked);
        assert!(scene.progress.try_recv().is_err());
    }
}

#[tokio::test]
async fn parent_stop_reaps_grandchild_and_discards_early_receipt() {
    let mut scene = Scene::start("wait", Protocol::JsonLines).await;
    let event = timeout(Duration::from_secs(5), scene.progress.recv())
        .await
        .unwrap()
        .unwrap();
    let path = scene
        .dir
        .path()
        .join("state")
        .join(event.id)
        .join("work/pids");
    let pids = fs::read_to_string(path).unwrap();
    let alive = || {
        pids.split_whitespace()
            .filter(|pid| Path::new("/proc").join(pid).exists())
            .count()
    };
    assert_eq!(alive(), 2);
    assert_eq!(
        timeout(Duration::from_secs(3), scene.live.stop())
            .await
            .unwrap()
            .unwrap(),
        StopStatus::Stopped
    );
    assert_eq!(alive(), 0);
    let items = scene.finish().await;
    let (how, text) = result(&items);
    assert!(matches!(how, How::Unknown | How::Cut));
    assert!(!text.contains("review"));
}

#[tokio::test]
async fn surviving_tree_keeps_parent_stop_unconfirmed() {
    let mut scene = Scene::start("wait", Protocol::JsonLines).await;
    let event = timeout(Duration::from_secs(5), scene.progress.recv())
        .await
        .unwrap()
        .unwrap();
    let root = scene.dir.path().join("state").join(event.id);
    // The journal, not worker output, identifies the trusted supervisor.
    let log = fs::read_to_string(scene.dir.path().join(event.session.name)).unwrap();
    let pid = log
        .lines()
        .find_map(|line| {
            let batch:serde_json::Value = serde_json::from_str(line).ok()?;
            batch["lines"].as_array()?.iter().find_map(|entry| {
                serde_json::from_str::<serde_json::Value>(entry.as_str()?).ok()?["launched"]["identity"]["pid"].as_u64()
            })
        })
        .unwrap()
        .to_string();
    let signal = |name: &str| {
        Command::new("/bin/kill")
            .args([name, &pid])
            .status()
            .unwrap()
            .success()
    };
    assert!(signal("-STOP"));
    let stopped = timeout(Duration::from_secs(6), async {
        let first = scene.live.stop().await?;
        scene.live.close().await?;
        scene.live = scene
            .app
            .open(
                scene.key.clone(),
                scene.settings.clone(),
                Open::Resume,
                None,
            )
            .await?;
        let second = scene.live.stop().await?;
        let third = scene.live.stop().await?;
        Ok::<_, psyche_runtime::Error>([first, second, third])
    })
    .await;
    assert!(signal("-CONT"));
    for status in stopped.unwrap().unwrap() {
        assert!(matches!(status, StopStatus::StillRunning(_)), "{status:?}");
    }
    timeout(Duration::from_secs(5), async {
        while !root.join("gone").exists() || Path::new("/proc").join(&pid).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(scene.live.stop().await.unwrap(), StopStatus::Stopped);
    let items = scene.finish().await;
    assert!(
        !items
            .iter()
            .any(|i| matches!(i.event, Entry::ToolResult { how: How::Done, .. }))
    );
}

#[tokio::test]
async fn new_child_name_cannot_repeat_an_uncertain_action() {
    let mut scene = Scene::start("repeat", Protocol::JsonLines).await;
    let mut events = scene.live.events_after(0);
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Question {
                id, call, reason, ..
            } if call.act.id > 0 => {
                assert_eq!(reason, psyche_runtime::Reason::Unknown);
                scene.live.answer(id, Decision::No).await.unwrap();
                break;
            }
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Ended { .. } => panic!("no warning"),
            _ => {}
        }
    }
    scene.finish().await;
    let items = journal(scene.dir.path(), scene.key.clone()).await;
    assert!(
        items
            .iter()
            .any(|i| matches!(&i.event,Entry::ChildSettled(end) if end.how == ChildHow::Unknown))
    );
    assert_eq!(scene.progress.try_recv().unwrap().percent, 17);
    assert!(scene.progress.try_recv().is_err());
}

#[test]
fn artifact_evidence_must_be_a_private_regular_file_with_exact_bytes() {
    use psyche_outlets::worker::Artifact;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("report");
    let source = dir.path().join("original");
    let verify = || {
        psyche_children::worker::verify(
            dir.path(),
            &["report".into()],
            vec![Artifact {
                path: "report".into(),
                text: "review".into(),
            }],
        )
    };
    fs::write(&source, "review").unwrap();
    std::os::unix::fs::symlink(&source, &file).unwrap();
    assert!(verify().is_none());
    fs::remove_file(&file).unwrap();
    fs::hard_link(&source, &file).unwrap();
    assert!(verify().is_none());
    fs::remove_file(&source).unwrap();
    assert!(verify().is_some());
    fs::write(file, "broken").unwrap();
    assert!(verify().is_none());
}

#[test]
fn supervisor_confines_real_workers() {
    assert!(
        Command::new("/usr/bin/python3")
            .arg("-ISB")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/external/test_supervisor.py"
            ))
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn missing_external_child_storage_stops_the_parent_before_release() {
    let mut scene = Scene::start("missing-store", Protocol::JsonLines).await;
    scene.expect_stop(Module::Mnemosyne).await;
    assert!(scene.progress.try_recv().is_err());
}

#[tokio::test]
async fn child_prose_or_model_failure_cannot_replace_a_verified_receipt() {
    for (mode, outcome) in [
        ("skip", ChildHow::Failed),
        ("masked", ChildHow::Unknown),
        ("ok", ChildHow::Done),
        ("refused", ChildHow::Done),
        ("offline", ChildHow::Done),
        ("exhaust", ChildHow::Done),
        ("limit", ChildHow::Done),
        ("truncated", ChildHow::Done),
    ] {
        let mut scene = Scene::start(mode, Protocol::JsonLines).await;
        if matches!(mode, "offline" | "exhaust") {
            scene.expect_stop(Module::Gateway).await;
            let progress = scene.progress.try_recv().unwrap();
            let saved = journal(scene.dir.path(), progress.session).await;
            assert_eq!(result(&saved).0, How::Done);
            scene.repaired.store(true, Ordering::SeqCst);
            scene.live = scene
                .app
                .open(
                    scene.key.clone(),
                    scene.settings.clone(),
                    Open::Resume,
                    None,
                )
                .await
                .unwrap();
        }
        let child = scene.finish().await;
        if matches!(mode, "offline" | "exhaust") {
            assert!(scene.progress.try_recv().is_err(), "worker ran twice");
        }
        let parent = journal(scene.dir.path(), scene.key.clone()).await;
        let settled = parent
            .iter()
            .find_map(|i| match &i.event {
                Entry::ChildSettled(end) => Some(end),
                _ => None,
            })
            .unwrap();
        assert_eq!(settled.how, outcome, "{mode}");
        let assessed = scene.answers.0.lock().unwrap();
        if outcome == ChildHow::Done {
            assert_eq!(settled.result, result(&child).1);
            assert_eq!(assessed.as_slice(), std::slice::from_ref(&settled.result));
        } else {
            assert!(settled.result.is_empty());
            assert!(assessed.is_empty());
        }
    }
}
