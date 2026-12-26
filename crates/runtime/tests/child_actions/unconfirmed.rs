// SPDX-License-Identifier: MIT
use super::*;
use psyche_record::Sessions;
use psyche_runtime::{Error, Stopped as Report};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::sync::Notify;

#[derive(Default)]
struct State {
    started: Notify,
    launches: AtomicUsize,
    gone: AtomicBool,
    confirmed: AtomicBool,
    interrupt: Notify,
    updates: AtomicUsize,
    expire: Notify,
}

#[derive(Clone)]
struct Worker(Arc<State>);

impl Tools for Worker {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_ne!(begun.session(), &parent());
        assert_eq!(begun.call().tool, "read");
        self.0.launches.fetch_add(1, SeqCst);
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(id, &self.identity());
        Box::pin(async {
            if self.0.gone.load(SeqCst) {
                self.0.confirmed.store(true, SeqCst);
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("read retried")
    }
}

impl Pending for Worker {
    fn identity(&self) -> Identity {
        Identity {
            pid: 51,
            start_time: 7,
            launch_id: [5; 16],
        }
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, self.identity());
        Some(self)
    }
}

impl Running for Worker {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async {
            self.0.started.notify_one();
            self.0.expire.notified().await;
            ActResult::Stopped {
                gone: false,
                text: "partial".into(),
            }
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: false,
                text: "partial".into(),
            }
        })
    }
}

struct Survey(Script, Arc<State>);
impl Model for Survey {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.0.wire(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        if !String::from_utf8_lossy(&wire.plain).contains("change course") {
            return self.0.send(wire, cancel);
        }
        Box::pin(async {
            self.1.updates.fetch_add(1, SeqCst);
            self.1.interrupt.notify_one();
            Ok(Box::new(Reply(
                vec![Piece::Text("waiting".into()), Piece::End(Stop::Done)].into_iter(),
            )) as Box<dyn Answering>)
        })
    }
}

async fn scene(format: Format, interrupt: bool, reopen: bool, expire: bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let store = Sessions::at(dir.path());
    let state = Arc::new(State::default());
    let mut parts = Parts::new(
        Arc::new(Survey(Script(format), state.clone())),
        Gate::new(Box::new(Allow)),
        move |key| {
            match store.resume(key) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => store.create(key),
                result => result,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    parts.classify = |_| Kind::Read;
    let adapter = Arc::new(Worker(state.clone()));
    parts.hands = Some(adapter.clone());
    parts.child_hands = Some(Arc::new(move |_, _| Ok(adapter.clone())));
    let app = Icarus::new(parts);
    let open = |how, input| app.open(parent(), opening(dir.path(), format), how, input);
    let mut live = open(
        Open::Create,
        Some(("choose route".into(), Delivery::Immediate)),
    )
    .await
    .unwrap();
    state.started.notified().await;
    if interrupt {
        live.say("change course", Delivery::Immediate)
            .await
            .unwrap();
        state.interrupt.notified().await;
    }
    if expire {
        state.expire.notify_one();
        // The child must have returned on its own before asking for a stop.
        loop {
            let items = db.entries(&parent()).unwrap().items;
            assert!(
                !items
                    .iter()
                    .any(|i| matches!(i.event, Entry::ChildSettled(_) | Entry::Ended { .. }))
            );
            if items
                .iter()
                .any(|i| matches!(i.event, Entry::Loop(psyche_loop::Event::Stop)))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    }
    let pending = Report::StillRunning(vec![Act {
        id: 0,
        rev: 0,
        kind: Kind::Child,
    }]);
    assert_eq!(live.stop().await.unwrap(), pending);
    assert_eq!(
        live.say("another", Delivery::Immediate).await,
        Err(Error::Busy)
    );
    assert_eq!(live.stop().await.unwrap(), pending);
    if reopen {
        live.close().await.unwrap();
        let items = db.entries(&parent()).unwrap().items;
        assert!(
            !items
                .iter()
                .any(|i| matches!(i.event, Entry::ChildSettled(_) | Entry::Ended { .. }))
        );
        live = open(Open::Resume, None).await.unwrap();
        assert_eq!(live.stop().await.unwrap(), pending);
        live.close().await.unwrap();
    }
    state.gone.store(true, SeqCst);
    if reopen {
        live = open(Open::Resume, None).await.unwrap();
    }
    assert!(state.confirmed.load(SeqCst) || !reopen);
    assert_eq!(live.stop().await.unwrap(), Report::Stopped);
    assert!(state.confirmed.load(SeqCst));
    live.close().await.unwrap();
    open(Open::Resume, None)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let items = db.entries(&parent()).unwrap().items;
    let mut receipts = Vec::new();
    for item in items {
        match item.event {
            Entry::ChildStarted(start) => {
                let child = db.entries(&start.child).unwrap();
                assert_eq!(child.launches.len(), 1);
                assert_eq!(
                    child
                        .items
                        .iter()
                        .filter(|i| matches!(i.event, Entry::Ended { .. }))
                        .count(),
                    1
                );
                receipts.push("started");
            }
            Entry::ChildSettled(end) => {
                assert_eq!(end.call_id, "survey");
                assert_eq!(end.how, ChildHow::Unknown);
                receipts.push("settled");
            }
            Entry::Ended { why, .. } => {
                assert_eq!(why, "Stopped");
                receipts.push("ended");
            }
            Entry::ToolResult { .. } | Entry::LateTool { .. } => panic!("duplicate result"),
            _ => {}
        }
    }
    assert_eq!(receipts, ["started", "settled", "ended"]);
    assert_eq!(state.launches.load(SeqCst), 1);
    assert_eq!(state.updates.load(SeqCst), usize::from(interrupt));
}

#[tokio::test]
async fn unconfirmed_child_stop() {
    for format in [Format::Messages, Format::Responses] {
        for reopen in [false, true] {
            for interrupt in [false, true] {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    scene(format, interrupt, reopen, false),
                )
                .await
                .unwrap_or_else(|_| panic!("{format:?} reopen={reopen} interrupt={interrupt}"));
            }
        }
    }
}

#[tokio::test]
async fn unconfirmed_child_timeout_after_immediate_words() {
    for format in [Format::Messages, Format::Responses] {
        for reopen in [false, true] {
            tokio::time::timeout(Duration::from_secs(5), scene(format, true, reopen, true))
                .await
                .unwrap_or_else(|_| panic!("{format:?} reopen={reopen}"));
        }
    }
}
