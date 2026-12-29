// SPDX-License-Identifier: AGPL-3.0-only
//! An outward action of a child can be uncertain too. The plugs hear of it under the child's own session.
use super::*;
use psyche_outlets::outlets::{Cx, Plug, PlugError, Plugs, Uncertain, UncertainIn};
use psyche_runtime::host::dispatch::Dispatcher;
use std::sync::Mutex;

#[derive(Clone, Default)]
struct Vague(Arc<Mutex<Vec<(SessionKey, String, String)>>>);
impl Plug<Uncertain> for Vague {
    fn name(&self) -> &str {
        "audit"
    }
    fn at<'a>(&'a self, input: &'a UncertainIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
        let session = SessionKey {
            owner: input.owner.clone(),
            name: input.session.clone(),
        };
        let told = (session, input.tool.clone(), input.call_id.clone());
        self.0.lock().unwrap().push(told);
        Box::pin(async { Err(PlugError("offline".into())) })
    }
}
impl Tools for Vague {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}
impl Pending for Vague {
    fn identity(&self) -> Identity {
        Identity {
            pid: 61,
            start_time: 1,
            launch_id: [6; 16],
        }
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}
impl Running for Vague {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async { ActResult::Unknown })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("a finished action was stopped")
    }
}

/// The child answers as soon as it has read what came of its action.
struct Brief(Script);
impl Model for Brief {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.0.wire(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let body = String::from_utf8_lossy(&wire.bytes);
        if body.contains("choose route") || !body.contains("\"tool_result\"") {
            return self.0.send(wire, cancel);
        }
        let pieces = vec![Piece::Text(RESULT.into()), Piece::End(Stop::Done)];
        Box::pin(async { Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

async fn drive_child(dir: &Path, resume: bool) -> Vague {
    let root = dir.to_owned();
    let mut parts = Parts::new(
        Arc::new(Brief(Script(Format::Messages))),
        Gate::new(Box::new(Allow)),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    let vague = Vague::default();
    let hands = vague.clone();
    parts.classify = |_| Kind::Outward;
    parts.hands = Some(Arc::new(vague.clone()));
    parts.child_hands = Some(Arc::new(move |_, _| Ok(Arc::new(hands.clone()))));
    parts.plugs = Dispatcher::new(Plugs {
        uncertain: vec![Box::new(vague.clone())],
        ..Plugs::default()
    })
    .unwrap();
    let words = ("choose route".into(), Delivery::Immediate);
    let live = Icarus::new(parts)
        .open(
            parent(),
            opening(dir, Format::Messages),
            if resume { Open::Resume } else { Open::Create },
            (!resume).then_some(words),
        )
        .await
        .unwrap();
    let mut events = live.events_after(0);
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let EventKind::Ended { answer, .. } = events.recv().await.unwrap().kind {
                return answer;
            }
        }
    })
    .await
    .unwrap();
    // The parent read the child's result, although the plug failed.
    assert_eq!(answer.as_deref(), Some("finished"));
    live.close().await.unwrap();
    vague
}

#[tokio::test]
async fn a_child_with_an_uncertain_action_is_heard_and_still_answers() {
    let dir = tempfile::tempdir().unwrap();
    let vague = drive_child(dir.path(), false).await;
    let told = std::mem::take(&mut *vague.0.lock().unwrap());
    let [(session, tool, call)] = &told[..] else {
        panic!("{told:?}")
    };
    assert_ne!(session, &parent());
    assert_eq!((tool.as_str(), call.as_str()), ("read", "inspect"));
    let journal = fs::read_to_string(dir.path().join(&session.name)).unwrap();
    assert_eq!(journal.matches("act.uncertain").count(), 1);
}

#[tokio::test]
async fn an_approved_but_unstarted_child_act_needs_a_current_resume_grant() {
    let dir = tempfile::tempdir().unwrap();
    let vague = drive_child(dir.path(), false).await;
    let key = vague.0.lock().unwrap()[0].0.clone();
    // Restore both files to the crash boundary before the child prepared a worker.
    for (name, marker) in [
        (parent().name, r#"\"kind\":\"child_started\""#),
        (key.name.clone(), r#"\"event\":\"allowed\""#),
    ] {
        let file = dir.path().join(name);
        let journal = fs::read_to_string(&file).unwrap();
        let mut prefix = String::new();
        for batch in journal.split_inclusive('\n') {
            prefix.push_str(batch);
            if batch.contains(marker) {
                break;
            }
        }
        assert!(prefix.contains(marker));
        fs::write(file, prefix).unwrap();
    }
    let resumed = drive_child(dir.path(), true).await;
    assert!(
        resumed.0.lock().unwrap().is_empty(),
        "worker ran without a resume grant"
    );
    let saved = journal(dir.path(), key).await;
    assert!(saved.iter().any(|item| matches!(
        item.event,
        Entry::ToolResult {
            how: How::Blocked,
            ..
        }
    )));
}

#[derive(Default)]
struct Pause {
    child_ready: tokio::sync::Notify,
    parent_stopping: tokio::sync::Notify,
    child_finished: tokio::sync::Notify,
    released: std::sync::atomic::AtomicBool,
}

struct PausedStore(FileStore, Arc<Pause>);

impl psyche_record::Store for PausedStore {
    fn open(
        &self,
        key: SessionKey,
    ) -> BoxFuture<'_, Result<psyche_outlets::store::Opened, StoreError>> {
        self.0.open(key)
    }
    fn append<'a>(
        &'a self,
        writer: &'a mut psyche_outlets::store::Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let seq = self.0.append(writer, after, lines).await?;
            if writer.key() != &parent() && lines.iter().any(|l| l.0.contains(r#""launched""#)) {
                self.1.child_ready.notify_one();
                self.1.parent_stopping.notified().await;
            }
            if writer.key() == &parent() && lines.iter().any(|l| l.0.contains(r#""event":"stop""#))
            {
                // Hold the parent's stop write until the child has decided on release.
                self.1.parent_stopping.notify_one();
                self.1.child_finished.notified().await;
            }
            Ok(seq)
        })
    }
}

struct Probe(Arc<Pause>);
impl Tools for Probe {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async { Ok(Box::new(Probe(self.0.clone())) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}
impl Pending for Probe {
    fn identity(&self) -> Identity {
        Vague::default().identity()
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        self.0
            .released
            .store(true, std::sync::atomic::Ordering::SeqCst);
        None
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        self.0.child_finished.notify_one();
    }
}

#[tokio::test]
async fn the_parent_stop_reaches_the_child_before_the_parent_sync_finishes() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let pause = Arc::new(Pause::default());
        let latch = pause.clone();
        let mut parts = Parts::new(
            Arc::new(Brief(Script(Format::Messages))),
            Gate::new(Box::new(Allow)),
            move |key| {
                let file = FileStore::open(root.join(&key.name))
                    .map_err(|e| StoreError::Unsure(e.to_string()))?;
                Ok(PausedStore(file, latch.clone()))
            },
        );
        let probe = Arc::new(Probe(pause.clone()));
        parts.hands = Some(probe.clone());
        parts.child_hands = Some(Arc::new(move |_, _| Ok(probe.clone())));
        let live = Icarus::new(parts)
            .open(
                parent(),
                opening(dir.path(), Format::Messages),
                Open::Create,
                Some(("choose route".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        pause.child_ready.notified().await;
        live.stop().await.unwrap();
        live.close().await.unwrap();
        assert!(!pause.released.load(std::sync::atomic::Ordering::SeqCst));
    })
    .await
    .unwrap();
}
