// SPDX-License-Identifier: MIT
use super::*;
use psyche_record::{Begun, tools::*};
use psyche_types::How as Outcome;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

async fn finish(parts: Parts, settings: Opening) {
    timeout(Duration::from_secs(5), async {
        let first = Some(("review".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(parent(), settings, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Question { .. } | EventKind::QuestionClosed { .. } => {
                    panic!("child question reached the parent")
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("finished"));
                    break;
                }
                _ => {}
            }
        }
        live.close().await.unwrap();
    })
    .await
    .expect("parent stalled waiting for child");
}

#[tokio::test]
async fn unavailable_child_store_settles_once_as_unknown() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("east")).unwrap();
    let root = dir.path().to_owned();
    let model = Arc::new(Script::default());
    let parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        if key != &parent() {
            return Err(StoreError::Unsure("child unavailable".into()));
        }
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let mut settings = opening(dir.path());
    settings.tools = vec![psyche_runtime::delegate_tool()];
    finish(parts, settings).await;

    let log = items(dir.path(), parent()).await;
    let children: Vec<_> = log
        .iter()
        .map(|i| &i.event)
        .filter(|e| matches!(e, Entry::ChildStarted(_) | Entry::ChildSettled(_)))
        .collect();
    assert!(matches!(
        children.as_slice(),
        [Entry::ChildStarted(start), Entry::ChildSettled(end)]
            if start.call_id == "survey" && end.call_id == start.call_id
                && end.how == ChildHow::Unknown
    ));
    let wires = model.0.lock().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&wires.last().unwrap().bytes).unwrap();
    let result = &body["messages"][2]["content"][0];
    assert_eq!(result["tool_use_id"], "survey");
    assert_eq!(result["is_error"], true);
}

#[derive(Default)]
struct SlowChild {
    script: Script,
    attempts: std::sync::atomic::AtomicUsize,
}

impl Model for SlowChild {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        if common::input(wire) == "inspect" {
            self.attempts.fetch_add(1, SeqCst);
            return Box::pin(std::future::pending());
        }
        self.script.send(wire, cancel)
    }
}

#[tokio::test(start_paused = true)]
async fn child_deadline_covers_retries_and_frees_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("east")).unwrap();
    let root = dir.path().to_owned();
    let model = Arc::new(SlowChild::default());
    let parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let mut settings = opening(dir.path());
    settings.grant.limits.ms = 2000;
    settings.grant.limits.retries = 3;
    finish(parts, settings).await;
    assert_eq!(model.attempts.load(SeqCst), 1);
    let log = items(dir.path(), parent()).await;
    assert!(log.iter().any(|i| matches!(
        &i.event, Entry::ChildSettled(end) if end.how == ChildHow::Cut && end.result.is_empty()
    )));
}

struct AskRead(Arc<AtomicBool>);

impl Rules for AskRead {
    fn may(&self, key: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        if call.tool == "read" {
            assert_ne!(key, &parent());
            assert!(!said_yes);
            self.0.store(true, SeqCst);
            return None;
        }
        Policy.may(key, call, said_yes)
    }
}

struct NoLaunch;

impl Tools for NoLaunch {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        panic!("refused tool launched")
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        panic!("unexpected reopen")
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("unexpected effect check")
    }
}

struct Attempt(&'static str);

impl Model for Attempt {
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
            let child = common::input(wire) == "inspect";
            let pieces = if body["messages"].as_array().unwrap().len() == 1 {
                let (id, tool, args) = if !child {
                    ("survey", "delegate", r#"{"name":"east","task":"inspect"}"#)
                } else if self.0 == "read" {
                    ("attempt", "read", "{}")
                } else {
                    ("attempt", "delegate", r#"{"name":"west","task":"check"}"#)
                };
                vec![
                    Piece::Block(Block::Call {
                        id: id.into(),
                        item_id: None,
                        tool: tool.into(),
                        args: Json(args.into()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            } else {
                let text = if child { "refused" } else { "finished" };
                vec![Piece::Text(text.into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn refused(tool: &'static str) -> Vec<Item> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let asked = Arc::new(AtomicBool::new(false));
    let gate = Gate::new(Box::new(AskRead(asked.clone())));
    let mut parts = Parts::new(Arc::new(Attempt(tool)), gate, move |key| {
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.classify = |_| Kind::Read;
    parts.child_hands = Some(Arc::new(|key, grant| {
        assert_ne!(key, &parent());
        assert_eq!(grant.tools, ["read"]);
        Ok(Arc::new(NoLaunch))
    }));
    let mut settings = opening(dir.path());
    settings.tools = vec![
        psyche_runtime::delegate_tool(),
        Tool {
            name: "read".into(),
            about: "Read a route.".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        },
    ];
    settings.grant.tools.push("read".into());
    finish(parts, settings).await;
    assert_eq!(asked.load(SeqCst), tool == "read");

    let log = items(dir.path(), parent()).await;
    let key = log
        .iter()
        .find_map(|i| match &i.event {
            Entry::ChildStarted(start) => Some(start.child.clone()),
            _ => None,
        })
        .unwrap();
    assert!(log.iter().any(|i| matches!(
        &i.event, Entry::ChildSettled(end)
            if end.how == ChildHow::Done && end.result == "refused"
    )));
    let child = items(dir.path(), key).await;
    assert!(child.iter().any(|i| matches!(
        &i.event, Entry::ToolResult { id, how: Outcome::Blocked, .. } if id == "attempt"
    )));
    child
}

#[tokio::test]
async fn child_permission_question_is_refused_internally() {
    let child = refused("read").await;
    for item in &child {
        if let Entry::Question { id, .. } = item.event {
            assert!(child.iter().any(|i| matches!(
                i.event, Entry::QuestionClosed { id: closed, yes: false } if closed == id
            )));
        }
    }
}

#[tokio::test]
async fn child_cannot_delegate_even_if_it_requests_the_hidden_tool() {
    let child = refused("delegate").await;
    assert!(matches!(&child[0].event, Entry::Opened(o)
        if o.grant.tools == ["read"] && o.tools.iter().all(|t| t.name != "delegate")
    ));
    assert!(
        !child
            .iter()
            .any(|i| matches!(i.event, Entry::ChildStarted(_) | Entry::ChildSettled(_)))
    );
}
