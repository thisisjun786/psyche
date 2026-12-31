// SPDX-License-Identifier: AGPL-3.0-only
//! A later delegation continues a finished child in its own journal.
#[allow(dead_code)]
mod common;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_record::Sessions;
use psys_runtime::{EventKind, How as Open, Icarus, Live, Parts, Worker};
use psys_types::*;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::timeout;

const FACT: &str = "The east bridge clears 17 metres.";

struct Policy;
impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        assert_eq!(call.act.kind, Kind::Child);
        Some(true)
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// The parent delegates whatever arguments the person's message holds. A
/// child learns the fact in its first run and can only repeat it afterwards.
#[derive(Default)]
struct Script {
    parent: Mutex<Vec<Wire>>,
    child: Mutex<Vec<Wire>>,
    /// Lets a slow child finish.
    go: tokio::sync::Notify,
}

fn last_text(wire: &Wire) -> (usize, String) {
    let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap()["content"].as_array().unwrap();
    let text = last.last().unwrap();
    let text = text["text"].as_str().or(text["content"].as_str());
    (messages.len(), text.unwrap_or_default().into())
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let (length, text) = last_text(wire);
            let say = |text: String| vec![Piece::Text(text), Piece::End(Stop::Done)];
            let pieces = if let Some(calls) = text.strip_prefix("ask ") {
                self.parent.lock().unwrap().push(wire.clone());
                let calls: Vec<Value> = serde_json::from_str(calls).unwrap();
                let mut pieces: Vec<_> = calls
                    .iter()
                    .enumerate()
                    .map(|(n, args)| {
                        Piece::Block(Block::Call {
                            // Reused on purpose. A provider only keeps open ones apart.
                            id: format!("call{n}"),
                            item_id: None,
                            tool: "delegate".into(),
                            args: Json(args.to_string()),
                        })
                    })
                    .collect();
                pieces.push(Piece::End(Stop::Calls));
                pieces
            } else if String::from_utf8_lossy(&wire.bytes).contains("ask [") {
                self.parent.lock().unwrap().push(wire.clone());
                say("noted".into())
            } else {
                self.child.lock().unwrap().push(wire.clone());
                if text.contains("wait") {
                    tokio::select! {
                        () = self.go.notified() => {}
                        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                    }
                }
                let mut pieces = if length == 1 {
                    say(FACT.into())
                } else {
                    let known = String::from_utf8_lossy(&wire.bytes).contains(FACT);
                    say(format!("{known}: {FACT}"))
                };
                // The first call reports 1, the next 2, and so on.
                let usage = Usage {
                    input: Some(length.div_ceil(2) as u64),
                    ..Usage::default()
                };
                pieces.insert(0, Piece::Usage(usage));
                pieces
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: name.into(),
    }
}

fn opening(dir: &Path) -> Opening {
    Opening {
        affinity: key("parent"),
        format: Format::Messages,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("survey".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        tools: vec![psys_runtime::delegate_tool()],
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: vec!["delegate".into()],
            limits: Limits {
                turns: 12,
                retries: 1,
                deaths: 4,
                all_deaths: 5,
                ms: 30_000,
            },
        },
    }
}

struct Scene {
    dir: tempfile::TempDir,
    model: Arc<Script>,
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("east")).unwrap();
        Self {
            dir,
            model: Arc::default(),
        }
    }

    fn sessions(&self) -> Sessions {
        Sessions::at(self.dir.path().join("sessions"))
    }

    async fn open(&self, name: &str) -> Live {
        let db = self.sessions();
        let mut parts = Parts::new(self.model.clone(), Gate::new(Box::new(Policy)), move |k| {
            match db.resume(k) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => db.create(k),
                other => other,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        // Two kits with the same tools and different instructions.
        parts.kit_workers = ["survey", "review"]
            .map(|kit| {
                let fixed = format!("Follow the {kit} kit.");
                let kit_tools = None;
                (kit.into(), Worker { fixed, kit_tools })
            })
            .into();
        Icarus::new(parts)
            .open(key(name), opening(self.dir.path()), Open::Either, None)
            .await
            .unwrap()
    }

    /// Ask for these delegations and wait for the end of the run.
    async fn ask(&self, live: &Live, calls: Value) {
        let mut events = live.events_after(u64::MAX);
        live.say(format!("ask {calls}"), Delivery::Immediate)
            .await
            .unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { answer, .. } => {
                        assert_eq!(answer.as_deref(), Some("noted"));
                        break;
                    }
                    EventKind::Failure(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
    }

    fn items(&self, name: &str) -> Vec<Item> {
        self.sessions().entries(&key(name)).unwrap().items
    }

    fn children(&self, parent: &str) -> Vec<SessionKey> {
        let items = self.items(parent);
        let starts = psys_runtime::WorkerReceipt::started(&items);
        starts.map(|(_, start)| start.child.clone()).collect()
    }

    /// The result the parent's model read last.
    fn told(&self) -> String {
        let text = last_text(self.model.parent.lock().unwrap().last().unwrap()).1;
        // The wire marks a tool's output as data.
        let mut lines: Vec<_> = text.lines().collect();
        lines.retain(|line| !line.starts_with("<<<"));
        lines.join("\n")
    }
}

#[tokio::test]
async fn a_finished_child_goes_on_with_its_history_and_its_exact_prefix() {
    let scene = Scene::new();
    let live = scene.open("parent").await;
    let first = json!([{"name":"scout","task":"Measure the bridge","folder":"east","tools":[]}]);
    scene.ask(&live, first).await;
    let child = scene.children("parent")[0].clone();
    // The parent's model learns what to call back.
    assert_eq!(
        scene.told(),
        format!("{FACT}\n\n[child session: {}]", child.name)
    );
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"What did you measure?","resume":child.name}]),
        )
        .await;
    assert!(scene.told().starts_with(&format!("true: {FACT}")));
    live.close().await.unwrap();

    // A third call names it by its name, after the whole program restarted.
    let live = scene.open("parent").await;
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"Say it again","resume":"scout","role":"surveyor"}]),
        )
        .await;
    assert!(scene.told().starts_with(&format!("true: {FACT}")));
    live.close().await.unwrap();

    assert_eq!(scene.children("parent"), vec![child.clone(); 3]);
    // Every request holds the bytes of the one before it, unchanged, at its front.
    let wires = scene.model.child.lock().unwrap();
    assert_eq!(wires.len(), 3);
    for pair in wires.windows(2) {
        assert!(pair[0].is_continued_by(&pair[1]));
        let end = *pair[0].ends.last().unwrap();
        assert!(end > 0);
        assert_eq!(pair[0].plain[..end], pair[1].plain[..end]);
    }
    let parents = scene.model.parent.lock().unwrap();
    assert!(parents.windows(2).all(|p| p[0].is_continued_by(&p[1])));

    // One journal holds it all, with a run for each call.
    let items = scene.items(&child.name);
    let opened = items.iter().filter(|i| matches!(i.event, Entry::Opened(_)));
    assert_eq!(opened.count(), 1);
    let ends: Vec<_> = items
        .iter()
        .filter(|i| matches!(i.event, Entry::Ended { .. }))
        .map(|i| i.run.0)
        .collect();
    assert_eq!(ends, [1, 2, 3]);

    // Each receipt tells only its own call, although the calls share an ID and
    // their recorded starts are equal.
    let parent = scene.items("parent");
    let receipts: Vec<_> = psys_runtime::WorkerReceipt::started(&parent)
        .map(|start| psys_runtime::WorkerReceipt::read(&parent, start, &items))
        .collect();
    let starts: Vec<_> = psys_runtime::WorkerReceipt::started(&parent)
        .map(|(_, start)| start)
        .collect();
    assert_eq!(starts[0], starts[1]);
    let tasks: Vec<_> = receipts
        .iter()
        .map(|r| r.spec.as_ref().unwrap().task.as_str())
        .collect();
    assert_eq!(
        tasks,
        [
            "Measure the bridge",
            "What did you measure?",
            "Say it again"
        ]
    );
    let again = format!("true: {FACT}");
    let summaries: Vec<_> = receipts.iter().map(|r| r.summary.as_str()).collect();
    assert_eq!(summaries, [FACT, &again, &again]);
    // The script reports a different count for each of the worker's calls.
    let inputs: Vec<_> = receipts.iter().map(|r| r.usage.input).collect();
    assert_eq!(inputs, [1, 2, 3]);
    assert!(receipts.iter().all(|r| r.usage.calls == 1));
}

#[tokio::test]
async fn only_a_finished_child_of_this_conversation_goes_on() {
    let scene = Scene::new();
    let live = scene.open("parent").await;
    let start = json!([{"name":"scout","task":"Measure","folder":"east","tools":[]}]);
    scene.ask(&live, start.clone()).await;
    let child = scene.children("parent")[0].name.clone();

    // Another conversation of the same owner cannot reach it.
    let other = scene.open("other").await;
    scene
        .ask(&other, json!([{"name":"x","task":"Go on","resume":child}]))
        .await;
    assert!(scene.told().contains("no such child"), "{}", scene.told());
    other.close().await.unwrap();
    assert!(scene.children("other").is_empty());

    // It keeps the folder it had. A call that asks for more hears so.
    for (extra, value) in [("folder", json!(".")), ("tools", json!(["read"]))] {
        let mut call = json!({"name":"x","task":"Go on","resume":"scout"});
        call[extra] = value;
        scene.ask(&live, json!([call])).await;
        assert!(scene.told().contains("keeps the folder, tools and kit"));
    }
    // The same restriction is no conflict.
    let same = json!([{"name":"scout","task":"Go on","resume":child,"folder":"east","tools":[]}]);
    scene.ask(&live, same).await;
    assert_eq!(scene.children("parent").len(), 2);

    // Of two calls at once, one waits for nothing and the other is refused.
    let calls = json!([
        {"name":"scout","task":"wait here","resume":"scout"},
        {"name":"scout","task":"Me too","resume":child},
    ]);
    let model = scene.model.clone();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        model.go.notify_one();
    });
    scene.ask(&live, calls).await;
    release.await.unwrap();
    assert_eq!(scene.children("parent").len(), 3);
    let refused = scene.items("parent").into_iter().any(|i| {
        matches!(i.event, Entry::ToolResult { how: How::Blocked, text, .. } if text.contains("still working"))
    });
    assert!(refused);
    live.close().await.unwrap();

    // A copy of the conversation shares the text, never the child.
    let end = scene.items("parent").last().unwrap().seq;
    let db = scene.sessions();
    db.fork(&key("parent"), end, "copy").await.unwrap();
    let copy = scene.open("copy").await;
    scene
        .ask(&copy, json!([{"name":"x","task":"Go on","resume":child}]))
        .await;
    assert!(scene.told().contains("copied from"), "{}", scene.told());
    scene.ask(&copy, start).await;
    let own = scene.children("copy").pop().unwrap().name;
    scene
        .ask(&copy, json!([{"name":"x","task":"Go on","resume":own}]))
        .await;
    assert!(scene.told().starts_with("true"));
    copy.close().await.unwrap();
}

#[tokio::test]
async fn a_stopped_child_goes_on_without_a_question() {
    let scene = Scene::new();
    let live = scene.open("parent").await;
    let task = json!([{"name":"scout","task":"wait for it","tools":[]}]);
    let mut events = live.events_after(u64::MAX);
    live.say(format!("ask {task}"), Delivery::Immediate)
        .await
        .unwrap();
    timeout(Duration::from_secs(10), async {
        while scene.model.child.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        live.stop().await.unwrap();
        while !matches!(events.recv().await.unwrap().kind, EventKind::Ended { .. }) {}
    })
    .await
    .unwrap();
    scene.model.go.notify_one();
    let again = json!([{"name":"scout","task":"wait for it","resume":"scout"}]);
    scene.ask(&live, again).await;
    let children = scene.children("parent");
    assert_eq!(children.len(), 2);
    assert_eq!(children[0], children[1]);
    live.close().await.unwrap();
}

#[tokio::test]
async fn a_child_goes_on_only_with_the_kit_it_opened_with() {
    let scene = Scene::new();
    let live = scene.open("parent").await;
    let start = json!([
        {"name":"scout","task":"Measure","tools":[],"kit":"survey"},
        {"name":"plain","task":"Measure","tools":[]},
    ]);
    scene.ask(&live, start).await;
    assert_eq!(scene.children("parent").len(), 2);
    for (who, kit) in [("scout", "review"), ("plain", "survey")] {
        let other = json!([{"name":who,"task":"Go on","resume":who,"tools":[],"kit":kit}]);
        scene.ask(&live, other).await;
        assert!(scene.told().contains("keeps the folder, tools and kit"));
    }
    assert_eq!(scene.children("parent").len(), 2);
    // Its own kit is no conflict, also on a later call that follows one without it.
    for extra in [json!({}), json!({"kit":"survey"})] {
        let mut call = json!({"name":"scout","task":"Go on","resume":"scout"});
        call.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        scene.ask(&live, json!([call])).await;
        assert!(scene.told().starts_with("true"), "{}", scene.told());
    }
    live.close().await.unwrap();
}
