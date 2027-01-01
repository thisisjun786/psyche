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
use psys_runtime::{EventKind, How as Open, Icarus, Live, Parts, Worker};
use psys_session_journal::Sessions;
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
    /// A second provider, if the host has one.
    other: Option<Arc<Other>>,
}

/// It serves `far` alone. A child reaches it only while `closed` is empty.
#[derive(Default)]
struct Other {
    model: Arc<Script>,
    closed: Mutex<Option<&'static str>>,
    down: std::sync::atomic::AtomicBool,
}

impl Model for Other {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        assert_eq!(request.model, "far");
        self.model.wire(request)
    }
    fn diagnostic(&self, _: &ModelError) -> Option<psys_outlets::model::Diagnostic> {
        Some(psys_outlets::model::Diagnostic {
            text: "The far account is empty.",
            resumes: None,
        })
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        if self.down.load(std::sync::atomic::Ordering::Relaxed) {
            return Box::pin(async { Err(ModelError::Fatal("private provider text".into())) });
        }
        self.model.send(wire, cancel)
    }
}

/// What a host with a second provider decides about hints.
fn route(parts: &mut Parts, other: &Arc<Other>) {
    let known = other.clone();
    parts.child_model = Some(Arc::new(move |parent, spec| {
        let far = match spec.model.as_deref() {
            None => false,
            Some("far" | "abroad/far") => true,
            Some(_) => return Err("model not configured"),
        };
        if let Some(why) = *known.closed.lock().unwrap() {
            return Err(why);
        }
        if spec.effort.as_deref() == Some("ultra") {
            return Err("unsupported effort");
        }
        Ok(psys_runtime::WorkerModel {
            format: parent.format,
            model: if far {
                "far".into()
            } else {
                parent.model.clone()
            },
            effort: spec.effort.clone().unwrap_or_default(),
            thinking: None,
            connection: far.then(|| "abroad".into()),
        })
    }));
    let other = other.clone();
    parts.child_connection = Some(Arc::new(move |route| {
        assert_eq!(route.connection.as_deref(), Some("abroad"));
        match *other.closed.lock().unwrap() {
            Some(why) => Err(why),
            None => Ok(psys_runtime::ChildConnection {
                model: other.clone(),
                window: Some(100_000),
            }),
        }
    }));
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("east")).unwrap();
        Self {
            dir,
            model: Arc::default(),
            other: None,
        }
    }

    fn abroad() -> (Self, Arc<Other>) {
        let other = Arc::new(Other::default());
        let scene = Self {
            other: Some(other.clone()),
            ..Self::new()
        };
        (scene, other)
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
        if let Some(other) = &self.other {
            route(&mut parts, other);
        }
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
    // the starts of the two continued ones are equal.
    let parent = scene.items("parent");
    let receipts: Vec<_> = psys_runtime::WorkerReceipt::started(&parent)
        .map(|start| psys_runtime::WorkerReceipt::read(&parent, start, &items))
        .collect();
    let starts: Vec<_> = psys_runtime::WorkerReceipt::started(&parent)
        .map(|(_, start)| start)
        .collect();
    assert_eq!(starts[1], starts[2]);
    // A continued call records the model it kept. The rest is the first call's.
    let kept = starts[1].route.as_ref().unwrap();
    assert_eq!((kept.model.as_str(), &kept.connection), ("local", &None));
    assert_eq!(starts[0].route, None);
    assert_eq!(
        (&starts[0].child, &starts[0].grant),
        (&starts[1].child, &starts[1].grant)
    );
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

#[tokio::test]
async fn a_child_runs_on_another_connection_and_stays_there() {
    let (scene, other) = Scene::abroad();
    let live = scene.open("parent").await;
    let task = json!([{"name":"scout","task":"Measure","tools":[],"model":"far","effort":"high"}]);
    scene.ask(&live, task).await;
    let child = scene.children("parent")[0].name.clone();
    // The other provider answered it, and the parent's saw no request of it.
    assert_eq!(other.model.child.lock().unwrap().len(), 1);
    assert!(scene.model.child.lock().unwrap().is_empty());
    assert_eq!(scene.told(), format!("{FACT}\n\n[child session: {child}]"));
    live.close().await.unwrap();

    // A restart and calls without a hint do not bring it back to the parent's.
    let live = scene.open("parent").await;
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"Again","resume":child}]),
        )
        .await;
    assert!(scene.told().starts_with(&format!("true: {FACT}")));
    assert!(!scene.told().contains("fallback"));
    for (same, asked) in [(true, "abroad/far"), (false, "local")] {
        let call = json!([{"name":"scout","task":"Again","resume":child,"model":asked}]);
        scene.ask(&live, call).await;
        let note = "[model fallback: requested 'local' unavailable (a continued child keeps its model and effort); ran on 'far']";
        assert_eq!(scene.told().contains(note), !same, "{}", scene.told());
    }
    {
        let wires = other.model.child.lock().unwrap();
        assert_eq!(wires.len(), 4);
        assert!(wires.windows(2).all(|p| p[0].is_continued_by(&p[1])));
    }

    // Without that connection it cannot go on. Its history goes nowhere else.
    *other.closed.lock().unwrap() = Some("provider not signed in");
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"Again","resume":child}]),
        )
        .await;
    let told = scene.told();
    assert!(
        told.contains("connection abroad is unavailable (provider not signed in)"),
        "{told}"
    );
    assert_eq!(other.model.child.lock().unwrap().len(), 4);
    assert!(scene.model.child.lock().unwrap().is_empty());
    live.close().await.unwrap();
}

#[tokio::test]
async fn a_fallback_names_the_request_the_reason_and_the_model_that_ran() {
    let (scene, other) = Scene::abroad();
    let live = scene.open("parent").await;
    let mut ran = 0;
    for (hint, closed, note) in [
        (
            json!({"model":"far"}),
            Some("provider not signed in"),
            "requested 'far' unavailable (provider not signed in)",
        ),
        (
            json!({"model":"nobody"}),
            None,
            "requested 'nobody' unavailable (model not configured)",
        ),
        (
            json!({"model":"far","effort":"ultra"}),
            None,
            "requested 'far' at effort 'ultra' unavailable (unsupported effort)",
        ),
        (
            json!({"effort":"ultra"}),
            None,
            "requested effort 'ultra' unavailable (unsupported effort)",
        ),
    ] {
        *other.closed.lock().unwrap() = closed;
        let mut call = json!({"name":"scout","task":"Measure","tools":[]});
        for (name, value) in hint.as_object().unwrap() {
            call[name] = value.clone();
        }
        scene.ask(&live, json!([call])).await;
        ran += 1;
        assert_eq!(scene.model.child.lock().unwrap().len(), ran);
        let line = format!("{FACT}\n\n[model fallback: {note}; ran on 'local']\n\n[child session:");
        assert!(scene.told().starts_with(&line), "{}", scene.told());
    }
    assert!(other.model.child.lock().unwrap().is_empty());
    live.close().await.unwrap();
    // The parent reads the same bytes after a restart.
    let live = scene.open("parent").await;
    scene
        .ask(&live, json!([{"name":"scout","task":"Measure","tools":[]}]))
        .await;
    assert!(!scene.told().contains("fallback"));
    {
        let parents = scene.model.parent.lock().unwrap();
        assert!(parents.windows(2).all(|p| p[0].is_continued_by(&p[1])));
    }
    live.close().await.unwrap();
}

#[tokio::test]
async fn an_outage_of_another_connection_ends_only_its_child() {
    let (scene, other) = Scene::abroad();
    other.down.store(true, std::sync::atomic::Ordering::Relaxed);
    let live = scene.open("parent").await;
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"Measure","tools":[],"model":"far"}]),
        )
        .await;
    let told = scene.told();
    assert!(
        told.starts_with("The child's connection abroad failed. The far account is empty."),
        "{told}"
    );
    assert!(!told.contains("private provider text"));
    assert!(scene.model.child.lock().unwrap().is_empty());
    // The conversation goes on, and so can the child once it is back.
    other
        .down
        .store(false, std::sync::atomic::Ordering::Relaxed);
    scene
        .ask(
            &live,
            json!([{"name":"scout","task":"Measure","resume":"scout"}]),
        )
        .await;
    assert_eq!(other.model.child.lock().unwrap().len(), 1);
    live.close().await.unwrap();
}
