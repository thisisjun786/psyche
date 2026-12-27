// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::worker::{Progress, Protocol};
use psyche_runtime::{Decision, Live, Stopped as StopStatus, external::ExternalWorker};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use tokio::{sync::mpsc, time::timeout};

struct Propose(&'static str);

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
            let retry = !parent
                && self.0 == "crash"
                && text.contains("tool_result")
                && !text.contains("retry");
            let pieces = if text.contains("tool_result") && !retry {
                vec![Piece::Text("acknowledged".into()), Piece::End(Stop::Done)]
            } else {
                let (tool, args) = if parent {
                    (
                        "delegate",
                        json!({"name":"review", "task":"review file", "tools":["write"]}),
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

struct Scene {
    dir: tempfile::TempDir,
    live: Live,
    progress: mpsc::Receiver<Progress>,
    key: SessionKey,
}

impl Scene {
    async fn start(mode: &'static str, protocol: Protocol) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let program = root.join("worker");
        fs::write(&program, include_bytes!("worker.py")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let state = root.join("state");
        fs::create_dir(&state).unwrap();
        let gate = Gate::new(Box::new(Policy(state.clone(), mode == "revoke")));
        let mut parts = Parts::new(Arc::new(Propose(mode)), gate, move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        });
        let (send, progress) = mpsc::channel(8);
        parts.child_hands = Some(Arc::new(move |key, grant| {
            assert_eq!(grant.tools, ["write"]);
            Ok(Arc::new(ExternalWorker::new(
                key.clone(),
                "write".into(),
                program.clone(),
                state.clone(),
                protocol,
                send.clone(),
            )))
        }));
        parts.hidden = vec!["secret-password".into()];
        let mut settings = opening(dir.path(), Format::Messages);
        let mut key = parent();
        if protocol == Protocol::JsonRpc {
            key.owner = Owner::new("editor", "author", "reviewer").unwrap();
            settings.affinity = key.clone();
        }
        settings.tail = "private parent memory".into();
        let live = Icarus::new(parts)
            .open(
                key.clone(),
                settings,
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
            progress,
            key,
        }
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
        let mut scene = Scene::start("ok", protocol).await;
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
            json!([{"path":"result.txt","text":"review"}])
        );
        assert!(scene.progress.try_recv().is_err());
    }
}

#[tokio::test]
async fn only_a_matching_receipt_and_actual_file_count() {
    for mode in ["missing", "wrong", "link", "changed", "prose", "crash"] {
        let mut scene = Scene::start(mode, Protocol::JsonLines).await;
        let items = scene.finish().await;
        assert_eq!(result(&items).0, How::Unknown, "{mode}");
        assert_eq!(scene.progress.try_recv().unwrap().percent, 17);
        assert!(scene.progress.try_recv().is_err());
        if mode == "crash" {
            assert!(items.iter().any(
                |i| matches!(&i.event,Entry::ToolResult{id,how:How::Unknown,..} if id=="retry")
            ));
        }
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
    let mut scene = Scene::start("wait", Protocol::JsonRpc).await;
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
    let stopped = timeout(Duration::from_secs(5), scene.live.stop()).await;
    assert!(signal("-CONT"));
    assert!(matches!(
        stopped.unwrap().unwrap(),
        StopStatus::StillRunning(_)
    ));
    timeout(Duration::from_secs(5), async {
        while !root.join("gone").exists() || root.join("work").exists() {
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
