// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use tokio::sync::Barrier;

#[derive(Default)]
struct Paused {
    script: Script,
    started: tokio::sync::Notify,
    cancelled: Mutex<Option<Cancel>>,
}

impl Model for Paused {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        if common::input(wire).ends_with("inspect") {
            *self.cancelled.lock().unwrap() = Some(cancel.clone());
            self.started.notify_one();
            return Box::pin(std::future::pending());
        }
        self.script.send(wire, cancel)
    }
}

#[tokio::test]
async fn closing_parks_the_same_child_and_releases_its_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    fs::create_dir(root.join("east")).unwrap();
    let model = Arc::new(Paused::default());
    let parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let live = Icarus::new(parts)
        .open(
            parent(),
            opening(dir.path()),
            How::Create,
            Some(("review".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    live.close().await.unwrap();
    assert!(
        model
            .cancelled
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_cancelled()
    );
    let wire = model.script.0.lock().unwrap()[0].clone();
    fs::write(
        dir.path().join("front"),
        &wire.plain[..*wire.ends.last().unwrap()],
    )
    .unwrap();
    drive(dir.path(), true).await;
}

struct Parallel(Barrier);

impl Model for Parallel {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            if common::input(wire) != "review" {
                // Neither child can finish before its sibling reaches the model.
                self.0.wait().await;
                return std::future::pending().await;
            }
            let mut pieces = Vec::new();
            for name in ["east", "west"] {
                pieces.push(Piece::Block(Block::Call {
                    id: name.into(),
                    item_id: None,
                    tool: "delegate".into(),
                    args: Json(serde_json::json!({"name": name, "task": name}).to_string()),
                }));
            }
            pieces.push(Piece::End(Stop::Calls));
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

// Sequence numbers are local to each journal. Observe successful writes across all three.
struct Traced {
    file: FileStore,
    key: SessionKey,
    ends: Arc<Mutex<Vec<SessionKey>>>,
}

impl Store for Traced {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.file.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let seq = self.file.append(writer, after, lines).await?;
            for line in lines {
                let value: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                if value["item"]["kind"] == "ended" {
                    self.ends.lock().unwrap().push(self.key.clone());
                }
            }
            Ok(seq)
        })
    }
}

#[tokio::test]
async fn stop_waits_for_both_parallel_children_and_ends_output() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let model = Arc::new(Parallel(Barrier::new(3)));
    let ends = Arc::new(Mutex::new(Vec::new()));
    let trace = ends.clone();
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name))
            .map(|file| Traced {
                file,
                key: key.clone(),
                ends: trace.clone(),
            })
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.classify = |_| Kind::Child;
    let mut config = opening(dir.path());
    config.tools = vec![psyche_runtime::delegate_tool()];
    let live = Icarus::new(parts)
        .open(
            parent(),
            config,
            How::Create,
            Some(("review".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    timeout(Duration::from_secs(5), model.0.wait())
        .await
        .expect("both child model calls must overlap");
    let stopped = timeout(Duration::from_secs(5), live.stop()).await.unwrap();
    assert_eq!(stopped, Ok(psyche_runtime::Stopped::Stopped));
    let committed = ends.lock().unwrap().clone();
    assert_eq!(committed.len(), 3);
    assert_eq!(committed[2], parent());
    assert_ne!(committed[0], committed[1]);
    live.close().await.unwrap();

    let mut cuts = Vec::new();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::ToolEnded { call_id, how } => {
                assert_eq!(how, psyche_types::How::Cut);
                cuts.push(call_id);
            }
            EventKind::Ended { why, answer } => {
                assert_eq!(why, "Stopped");
                assert_eq!(answer, None);
                break;
            }
            EventKind::Failure(e) => panic!("{e}"),
            _ => {}
        }
    }
    cuts.sort();
    assert_eq!(cuts, ["east", "west"]);
    assert_eq!(events.recv().await, None, "output after parent end");
    let log = items(dir.path(), parent()).await;
    assert!(matches!(log.last().unwrap().event, Entry::Ended { .. }));
    assert!(
        !log.iter()
            .any(|i| matches!(i.event, Entry::LateTool { .. }))
    );
}
