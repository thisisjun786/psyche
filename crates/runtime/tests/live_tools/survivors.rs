// SPDX-License-Identifier: MIT
use super::interruptions::{scenarios::scenario, settings};
use super::*;
use std::sync::{Mutex, atomic::AtomicBool};

const TOOLS: &[&str] = &["notify", "read", "send"];

async fn crash_at_release(path: &Path) -> PathBuf {
    let (parts, counts) = scenario(path, &[&["notify"]], false);
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(TOOLS), How::Create, first)
        .await
        .unwrap();
    let mut events = live.events();
    assert!(matches!(
        next_action(&mut events).await,
        EventKind::ToolStarted { .. }
    ));
    assert_eq!(
        next_action(&mut events).await,
        EventKind::ToolEnded {
            call_id: "a_0".into(),
            how: Outcome::Unknown,
        }
    );
    live.close().await.unwrap();
    assert_eq!(*counts.ledger.lock().unwrap(), ["notify"]);
    // Waiting::release copied the receipt before the original worker finished.
    path.with_extension("crash")
}

#[derive(Default)]
struct Tree {
    alive: AtomicBool,
    uncertain: AtomicBool,
    gone: AtomicBool,
    probes: AtomicUsize,
    launches: Mutex<Vec<String>>,
}

struct Fresh(Identity);

impl Pending for Fresh {
    fn identity(&self) -> Identity {
        self.0.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, self.0);
        Some(Box::new(Process::Completed))
    }
}

impl Tools for Tree {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let mut launches = self.launches.lock().unwrap();
        launches.push(begun.call().tool.clone());
        let id = u8::try_from(launches.len()).unwrap();
        let pending = Fresh(Identity {
            pid: 5000 + u32::from(id),
            start_time: 100 + u64::from(id),
            launch_id: [id; 16],
        });
        Box::pin(async move { Ok(Box::new(pending) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async move {
            self.probes.fetch_add(1, SeqCst);
            if self.gone.load(SeqCst) {
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }

    fn survivors<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> BoxFuture<'a, Option<Vec<(u32, String)>>> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async move {
            if self.uncertain.load(SeqCst) {
                return None;
            }
            Some(if self.alive.load(SeqCst) {
                vec![(4123, "sample-server".into())]
            } else {
                vec![]
            })
        })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("the original tree was never confirmed gone by reopen")
    }
}

fn assert_survivor(text: &str) {
    assert!(
        text.contains("4123") && text.contains("sample-server"),
        "{text}"
    );
}

struct Conversation;

impl Model for Conversation {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let block = &last["content"][0];
            let answer = |text: &str| [Piece::Text(text.into()), Piece::End(Stop::Done)];
            let pieces = if block["type"] == "tool_result" {
                let id = block["tool_use_id"].as_str().unwrap();
                let text = block["content"].as_str().unwrap();
                match id {
                    "a_0" => assert!(text.to_lowercase().contains("unknown")),
                    "before" | "after" => {
                        assert_eq!(block["is_error"], true);
                        assert_survivor(text);
                    }
                    "uncertain" | "again" => {
                        assert_eq!(block["is_error"], true);
                        assert!(text.contains("could not be confirmed as ended"), "{text}");
                    }
                    "read" | "retry" => assert_eq!(text, "sample data"),
                    _ => panic!("unexpected tool result {block}"),
                }
                answer(id)
            } else {
                let words = block["text"].as_str().unwrap();
                match words {
                    "hello" => answer("hello back"),
                    "read" | "before" | "after" | "retry" | "uncertain" | "again" => [
                        Piece::Block(Block::Call {
                            item_id: None,
                            id: words.into(),
                            tool: if words == "read" { "read" } else { "send" }.into(),
                            args: Json(ARGS.into()),
                        }),
                        Piece::End(Stop::Calls),
                    ],
                    _ => panic!("unexpected request {last}"),
                }
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn result(events: &mut Events, id: &str, expected: Outcome) {
    let mut output = String::new();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Used(_) => {}
            EventKind::ToolStarted { call_id, .. } => assert_eq!(call_id, id),
            EventKind::ToolOutput { call_id, text } => {
                assert_eq!(call_id, id);
                output.push_str(&text);
            }
            EventKind::ToolEnded { call_id, how } => {
                assert_eq!(call_id, id);
                assert_eq!(how, expected);
                break;
            }
            other => panic!("unexpected event for {id}: {other:?}"),
        }
    }
    if matches!(id, "uncertain" | "again") {
        assert!(output.contains("could not be confirmed as ended"));
    } else if expected == Outcome::Blocked {
        assert_survivor(&output);
    }
    assert!(matches!(
        next_action(events).await,
        EventKind::Ended { answer: Some(answer), .. } if answer == id
    ));
}

#[tokio::test]
async fn surviving_worker_blocks_only_outward_calls_until_it_exits() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let crash = crash_at_release(&dir.path().join("chat")).await;
        let tree = Arc::new(Tree {
            alive: AtomicBool::new(true),
            ..Tree::default()
        });
        let reopen = || async {
            let (mut parts, _, _) = fixture(&crash, Conversation, false);
            parts.hands = Some(tree.clone());
            Icarus::new(parts)
                .open(key(), settings(TOOLS), How::Resume, None)
                .await
                .unwrap()
        };
        let live = reopen().await;
        let mut events = live.events();
        result(&mut events, "a_0", Outcome::Unknown).await;
        assert!(tree.launches.lock().unwrap().is_empty());

        live.say("hello", Delivery::Immediate).await.unwrap();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { answer: Some(answer), .. } if answer == "hello back"
        ));
        live.say("read", Delivery::Immediate).await.unwrap();
        result(&mut events, "read", Outcome::Done).await;
        live.say("before", Delivery::Immediate).await.unwrap();
        result(&mut events, "before", Outcome::Blocked).await;
        assert_survivor(&live.stop().await.unwrap_err().to_string());
        assert_eq!(*tree.launches.lock().unwrap(), ["read"]);
        live.close().await.unwrap();

        let live = reopen().await;
        let mut events = live.events();
        live.say("after", Delivery::Immediate).await.unwrap();
        result(&mut events, "after", Outcome::Blocked).await;
        assert_eq!(*tree.launches.lock().unwrap(), ["read"]);

        tree.uncertain.store(true, SeqCst);
        live.say("uncertain", Delivery::Immediate).await.unwrap();
        result(&mut events, "uncertain", Outcome::Blocked).await;
        tree.uncertain.store(false, SeqCst);
        tree.alive.store(false, SeqCst);
        live.say("retry", Delivery::Immediate).await.unwrap();
        result(&mut events, "retry", Outcome::Done).await;
        assert_eq!(live.stop().await, Ok(psyche_runtime::Stopped::Stopped));
        live.close().await.unwrap();
        assert_eq!(*tree.launches.lock().unwrap(), ["read", "send"]);
    })
    .await
    .expect("survivor recovery stalled");
}

#[tokio::test]
async fn unlisted_worker_blocks_only_outward_calls_until_reopened_as_gone() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let crash = crash_at_release(&dir.path().join("chat")).await;
        let tree = Arc::new(Tree {
            uncertain: AtomicBool::new(true),
            ..Tree::default()
        });
        let (mut parts, _, _) = fixture(&crash, Conversation, false);
        parts.hands = Some(tree.clone());
        let live = Icarus::new(parts)
            .open(key(), settings(TOOLS), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        result(&mut events, "a_0", Outcome::Unknown).await;
        assert!(tree.probes.load(SeqCst) > 0);
        assert!(tree.launches.lock().unwrap().is_empty());

        live.say("hello", Delivery::Immediate).await.unwrap();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { answer: Some(answer), .. } if answer == "hello back"
        ));
        live.say("read", Delivery::Immediate).await.unwrap();
        result(&mut events, "read", Outcome::Done).await;

        for id in ["uncertain", "again"] {
            let before = tree.probes.load(SeqCst);
            live.say(id, Delivery::Immediate).await.unwrap();
            result(&mut events, id, Outcome::Blocked).await;
            assert!(tree.probes.load(SeqCst) > before);
            assert_eq!(*tree.launches.lock().unwrap(), ["read"]);
        }

        let before = tree.probes.load(SeqCst);
        tree.gone.store(true, SeqCst);
        live.say("retry", Delivery::Immediate).await.unwrap();
        result(&mut events, "retry", Outcome::Done).await;
        assert!(tree.probes.load(SeqCst) > before);
        live.close().await.unwrap();
        assert_eq!(*tree.launches.lock().unwrap(), ["read", "send"]);
    })
    .await
    .expect("unlisted worker recovery stalled");
}
