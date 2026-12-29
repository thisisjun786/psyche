// SPDX-License-Identifier: AGPL-3.0-only
use super::interruptions::{scenarios::scenario, settings};
use super::*;
use psyche_runtime::Live;
use std::sync::Mutex;

const SENDS: &[&str] = &["send_slow", "send"];

struct Recording {
    model: Arc<dyn Model>,
    requests: Mutex<Vec<Vec<u8>>>,
}

impl Model for Recording {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.model.wire(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.requests.lock().unwrap().push(wire.bytes.to_vec());
        self.model.send(wire, cancel)
    }
}

async fn start(parts: Parts, counts: &Counts) -> (Live, Events) {
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(SENDS), How::Create, first)
        .await
        .unwrap();
    let mut events = live.events();
    counts.first_started.notified().await;
    assert!(matches!(
        next_action(&mut events).await,
        EventKind::ToolStarted { call_id, call, .. }
            if call_id == "a_0" && call.act.kind == Kind::Outward
    ));
    (live, events)
}

async fn ended(events: &mut Events, id: &str, how: Outcome) {
    assert_eq!(
        next_action(events).await,
        EventKind::ToolEnded {
            call_id: id.into(),
            how,
        }
    );
}

async fn answered(events: &mut Events) {
    assert!(matches!(
        next_action(events).await,
        EventKind::Ended { answer: Some(text), .. } if text.contains("change plans")
    ));
}

#[tokio::test]
async fn immediate_words_cut_a_running_outward_act() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, counts) = scenario(&dir.path().join("chat"), &[SENDS], false);
        let model = Arc::new(Recording {
            model: parts.model.clone(),
            requests: Mutex::default(),
        });
        parts.model = model.clone();
        let (live, mut events) = start(parts, &counts).await;
        live.say("change plans", Delivery::Immediate).await.unwrap();
        // Never release the normal completion gate.
        ended(&mut events, "a_0", Outcome::Unknown).await;
        ended(&mut events, "b_0", Outcome::Blocked).await;
        answered(&mut events).await;
        live.close().await.unwrap();
        assert_eq!(counts.checks.load(SeqCst), 1);
        assert_eq!(counts.launches.load(SeqCst), 1);
        assert_eq!(*counts.ledger.lock().unwrap(), ["send_slow"]);

        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].starts_with(requests[0].strip_suffix(b"]}").unwrap()));
        let body: serde_json::Value = serde_json::from_slice(&requests[1]).unwrap();
        let blocks = body["messages"].as_array().unwrap()[2..]
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(blocks[0]["tool_use_id"], "a_0");
        let output = blocks[0]["content"].as_str().unwrap();
        assert!(output.contains("first chunk"), "{output}");
        assert!(output.to_lowercase().contains("unknown"), "{output}");
        assert_eq!(blocks[1]["tool_use_id"], "b_0");
        assert_eq!(blocks[1]["is_error"], true);
        assert_eq!(blocks[2]["text"], "change plans");
    })
    .await
    .expect("immediate words did not interrupt the send");
}

#[derive(Clone)]
struct Held {
    counts: Arc<Counts>,
    stopping: Arc<Notify>,
    gone: Arc<Notify>,
    retry: Arc<std::sync::atomic::AtomicBool>,
}

impl Tools for Held {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().tool, "send_slow");
        assert_eq!(self.counts.launches.fetch_add(1, SeqCst), 0);
        Box::pin(async move { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async move {
            if self.retry.swap(false, SeqCst) {
                Reopened::Alive(Box::new(Process::Streaming))
            } else {
                Reopened::Gone
            }
        })
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        assert_eq!(gone.receipt().identity, IDENTITY);
        self.counts.checks.fetch_add(1, SeqCst);
        Box::pin(async { Effect::Unknown })
    }
}

impl Pending for Held {
    fn identity(&self) -> Identity {
        IDENTITY
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, IDENTITY);
        Some(self)
    }
}

impl Running for Held {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        self.counts.first_started.notify_one();
        Box::pin(std::future::pending())
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async move {
            self.stopping.notify_one();
            self.gone.notified().await;
            if self.retry.load(SeqCst) {
                return Stopped {
                    gone: false,
                    text: "early output ".into(),
                };
            }
            Box::new(Process::Streaming).stop().await
        })
    }
}

#[tokio::test]
async fn the_next_request_waits_until_the_cut_act_is_gone() {
    held_stop(false).await;
}

#[tokio::test]
async fn a_second_stop_keeps_output_from_both_handles() {
    held_stop(true).await;
}

async fn held_stop(retry: bool) {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (mut parts, counts) = scenario(&path, &[&["send_slow"]], false);
        let held = Arc::new(Held {
            counts: counts.clone(),
            stopping: Arc::default(),
            gone: Arc::default(),
            retry: Arc::new(std::sync::atomic::AtomicBool::new(retry)),
        });
        parts.hands = Some(held.clone());
        let model = Arc::new(Recording {
            model: parts.model.clone(),
            requests: Mutex::default(),
        });
        parts.model = model.clone();
        let (live, mut events) = start(parts, &counts).await;
        live.say("change plans", Delivery::Immediate).await.unwrap();
        held.stopping.notified().await;
        assert!(fs::read_to_string(path).unwrap().contains("change plans"));
        assert_eq!(model.requests.lock().unwrap().len(), 1);
        assert_eq!(counts.checks.load(SeqCst), 0);
        held.gone.notify_one();
        ended(&mut events, "a_0", Outcome::Unknown).await;
        answered(&mut events).await;
        live.close().await.unwrap();
        assert_eq!(counts.checks.load(SeqCst), 1);
        assert_eq!(model.requests.lock().unwrap().len(), 2);
        if retry {
            let requests = model.requests.lock().unwrap();
            let text = std::str::from_utf8(&requests[1]).unwrap();
            assert!(text.contains("early output first chunk"), "{text}");
        }
    })
    .await
    .expect("send did not reach stop or resume after confirmation");
}

#[tokio::test]
async fn boundary_and_follow_up_cut_nothing() {
    for delivery in [Delivery::Boundary, Delivery::FollowUp] {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let (parts, counts) = scenario(&dir.path().join("chat"), &[SENDS], false);
            let (live, mut events) = start(parts, &counts).await;
            live.say("change plans", delivery).await.unwrap();
            counts.last_finished.notify_one();
            ended(&mut events, "a_0", Outcome::Done).await;
            assert!(matches!(
                next_action(&mut events).await,
                EventKind::ToolStarted { call_id, .. } if call_id == "b_0"
            ));
            ended(&mut events, "b_0", Outcome::Done).await;
            answered(&mut events).await;
            live.close().await.unwrap();
            assert_eq!(counts.checks.load(SeqCst), 0);
            assert_eq!(counts.launches.load(SeqCst), 2);
            assert_eq!(*counts.ledger.lock().unwrap(), ["send_slow", "send"]);
        })
        .await
        .expect("uninterrupted batch stalled");
    }
}
