// SPDX-License-Identifier: AGPL-3.0-only
//! Commands and children that go on beside the conversation.
#[expect(dead_code)]
mod common;
#[path = "background/delegates.rs"]
mod delegates;
#[path = "background/ends.rs"]
mod ends;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{
    EventKind, Events, How, Icarus, Live, Parts, Reason, delegate_tool, task_tools,
};
use psys_session_journal::{Begun, FileStore, tools::*};
use psys_types::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// One request that waits for the test to answer it.
struct Point {
    messages: Vec<Value>,
    tools: Value,
    reply: oneshot::Sender<Vec<Piece>>,
}

impl Point {
    fn say(self, text: &str) {
        let pieces = vec![Piece::Text(text.into()), Piece::End(Stop::Done)];
        self.reply.send(pieces).unwrap();
    }

    fn call(self, id: &str, tool: &str, args: Value) {
        self.calls(&[(id, tool, args)]);
    }

    fn calls(self, calls: &[(&str, &str, Value)]) {
        let blocks = calls.iter().map(|(id, tool, args)| {
            Piece::Block(Block::Call {
                item_id: None,
                id: (*id).into(),
                tool: (*tool).into(),
                args: Json(args.to_string()),
            })
        });
        let pieces = blocks.chain([Piece::End(Stop::Calls)]).collect();
        self.reply.send(pieces).unwrap();
    }

    /// Everything the newest message says.
    fn last(&self) -> String {
        self.messages.last().unwrap()["content"].to_string()
    }

    /// Whether this request only adds to an earlier one.
    fn extends(&self, before: &[Value]) {
        let bare = |message: &Value| {
            let mut message = message.clone();
            for block in message["content"].as_array_mut().unwrap() {
                block.as_object_mut().unwrap().remove("cache_control");
            }
            message
        };
        // Words and notes in a row share one message, which can still grow.
        for (at, old) in before.iter().enumerate() {
            let (old, new) = (bare(old), bare(&self.messages[at]));
            let (old, new) = (
                old["content"].as_array().unwrap(),
                new["content"].as_array().unwrap(),
            );
            assert_eq!(&new[..old.len()], old, "message {at} changed");
        }
    }
}

struct Script(mpsc::UnboundedSender<Point>);
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut body: Value = serde_json::from_slice(&wire.bytes).unwrap();
            let (reply, wait) = oneshot::channel();
            let point = Point {
                messages: serde_json::from_value(body["messages"].take()).unwrap(),
                tools: body["tools"].take(),
                reply,
            };
            let _ = self.0.send(point);
            // The test can end while a request waits.
            let pieces = wait.await.unwrap_or_default();
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

/// A command that runs until the test ends it.
#[derive(Clone)]
struct Fake {
    output: Output,
    end: watch::Sender<Option<ActResult>>,
    stopped: Arc<AtomicBool>,
}

#[derive(Default)]
struct Shell {
    /// By command.
    fakes: Mutex<BTreeMap<String, Fake>>,
    launched: Mutex<Vec<Launched>>,
    reopened: Mutex<Vec<Identity>>,
    /// A stop cannot confirm the end.
    stubborn: AtomicBool,
    /// Something of the command is still there after its worker.
    left: AtomicBool,
}

impl Shell {
    fn fake(&self, command: &str) -> Fake {
        self.fakes.lock().unwrap()[command].clone()
    }
}

struct Waiting {
    identity: Identity,
    fake: Fake,
    background: bool,
    shell: Arc<Shell>,
}

impl Pending for Waiting {
    fn final_call(&self) -> Option<&Call> {
        None
    }
    fn identity(&self) -> Identity {
        self.identity.clone()
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        let receipt = permit.receipt().clone();
        self.shell.launched.lock().unwrap().push(receipt);
        Some(Box::new(Process(*self)))
    }
}

struct Process(Waiting);
impl Running for Process {
    fn output(&self) -> Option<Output> {
        Some(self.0.fake.output.clone())
    }
    fn background(&self) -> bool {
        self.0.background
    }
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let mut end = self.0.fake.end.subscribe();
        Box::pin(async move {
            end.wait_for(Option::is_some)
                .await
                .unwrap()
                .clone()
                .unwrap()
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        self.0.fake.stopped.store(true, SeqCst);
        let gone = !self.0.shell.stubborn.load(SeqCst);
        let text = self.0.fake.output.text(usize::MAX);
        Box::pin(async move { Stopped { gone, text } })
    }
}

struct Hands(Arc<Shell>);
impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            let args: Value = serde_json::from_str(&begun.call().args).unwrap();
            let fake = Fake {
                output: Output::default(),
                end: watch::channel(None).0,
                stopped: Arc::default(),
            };
            let mut fakes = self.0.fakes.lock().unwrap();
            let command = args["command"].as_str().unwrap().to_owned();
            fakes.insert(command, fake.clone());
            let id = u8::try_from(fakes.len()).unwrap();
            Ok(Box::new(Waiting {
                identity: Identity {
                    pid: 40 + u32::from(id),
                    start_time: 1,
                    launch_id: [id; 16],
                },
                fake,
                background: args["background"] == true,
                shell: self.0.clone(),
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.0.reopened.lock().unwrap().push(identity.clone());
        let left = self.0.left.load(SeqCst);
        Box::pin(async move {
            if left {
                Reopened::CannotTell
            } else {
                Reopened::Gone
            }
        })
    }

    fn survivors<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Survivors> {
        let left = self.0.left.load(SeqCst);
        Box::pin(async move { left.then(|| vec![(41, "serve".into())]) })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

/// Allows everything until the person starts to plan.
struct Policy(Arc<AtomicBool>);
impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(call.act.kind == Kind::Read || !self.0.load(SeqCst))
    }
}

/// Knows an error by its name, as the host's own outline does.
struct Errors;
impl psys_runtime::Outline for Errors {
    fn outline(&self, _: psys_runtime::Printed, _: Cancel) -> BoxFuture<'_, psys_runtime::Shown> {
        Box::pin(async { Default::default() })
    }
    fn telling(&self, log: &str) -> Vec<std::ops::Range<usize>> {
        let errors = log.match_indices("error:");
        errors
            .map(|(at, _)| at..log[at..].find('\n').map_or(log.len(), |end| at + end + 1))
            .collect()
    }
}

struct Scene {
    live: Live,
    events: Events,
    points: mpsc::UnboundedReceiver<Point>,
    shell: Arc<Shell>,
    plan: Arc<AtomicBool>,
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    }
}

fn opening() -> Opening {
    let mut tools = vec![Tool {
        name: "shell".into(),
        about: "Run a command.".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
    }];
    tools.push(delegate_tool());
    tools.extend(task_tools());
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        shape: None,
        grant: ChildGrant {
            folder: "/".into(),
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
            limits: Limits {
                turns: 20,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 30_000,
            },
        },
        tools,
        parent: None,
    }
}

impl Scene {
    async fn open(dir: &Path, how: How, first: Option<&str>) -> Self {
        let (send, points) = mpsc::unbounded_channel();
        let shell = Arc::new(Shell::default());
        let plan = Arc::new(AtomicBool::new(false));
        let root = dir.to_owned();
        let mut parts = Parts::new(
            Arc::new(Script(send)),
            Gate::new(Box::new(Policy(plan.clone()))),
            move |key: &SessionKey| {
                FileStore::open(root.join(&key.name))
                    .map(|file| ends::Failing(file, root.join("fail")))
                    .map_err(|e| StoreError::Unsure(e.to_string()))
            },
        );
        let seat = psys_runtime::drive::seat::FileSeat::open(dir.join("seat")).unwrap();
        parts.seat = Some(Arc::new(seat));
        parts.hands = Some(Arc::new(Hands(shell.clone())));
        parts.outline = Some(Arc::new(Errors));
        let own = shell.clone();
        parts.child_hands = Some(Arc::new(move |_, _| Ok(Arc::new(Hands(own.clone())))));
        parts.child_tools = |name| name == "shell";
        parts.classify = |name| match name {
            "delegate" => Kind::Child,
            "shell" => Kind::Outward,
            _ => Kind::Read,
        };
        let first = first.map(|text| (text.into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), opening(), how, first)
            .await
            .unwrap();
        let events = match how {
            How::Resume => live.events(),
            _ => live.events_after(0),
        };
        Self {
            live,
            events,
            points,
            shell,
            plan,
        }
    }

    async fn point(&mut self) -> Point {
        let point = timeout(Duration::from_secs(5), self.points.recv()).await;
        point.expect("no request came").expect("model closed")
    }

    /// Read events until one answers, and give everything before it as well.
    async fn until<T>(&mut self, mut pick: impl FnMut(&EventKind) -> Option<T>) -> T {
        timeout(Duration::from_secs(5), async {
            loop {
                let kind = self.events.recv().await.expect("driver closed").kind;
                if let Some(found) = pick(&kind) {
                    return found;
                }
                if let EventKind::Failure(error) = kind {
                    panic!("{error}");
                }
            }
        })
        .await
        .expect("the event never came")
    }

    async fn answered(&mut self, text: &str) {
        let answer = self
            .until(|kind| match kind {
                EventKind::Ended { answer, .. } => Some(answer.clone()),
                _ => None,
            })
            .await;
        assert_eq!(answer.as_deref(), Some(text));
    }

    async fn say(&self, text: &str) {
        self.live.say(text, Delivery::Immediate).await.unwrap();
    }

    /// Start `command` in the background and return the request that has its id.
    async fn start(&mut self, command: &str) -> (Point, String) {
        let args = json!({"command": command, "background": true});
        self.point().await.call(command, "shell", args);
        let next = self.point().await;
        let text = next.last();
        let id = text
            .split_whitespace()
            .find(|word| word.starts_with("task-"));
        let id = id
            .unwrap_or_else(|| panic!("no handle in {text}"))
            .to_owned();
        (next, id)
    }

    /// Wait until this many commands run.
    async fn launched(&self, count: usize) {
        let launched = async {
            while self.shell.launched.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let started = timeout(Duration::from_secs(5), launched).await;
        started.expect("the command never started");
    }

    async fn close(self) {
        self.live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_command_in_the_background_leaves_the_model_free() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("build").await;
    let build = s.shell.fake("build");
    let seen = point.messages.clone();
    let tools = point.tools.clone();

    // Look at it, then at everything, and at something that does not exist.
    build.output.push("한 줄\nhalf".as_bytes());
    point.calls(&[
        ("look", "task_output", json!({"id": id})),
        ("list", "task_output", json!({})),
        ("none", "task_output", json!({"id": "task-999"})),
        ("bad", "task_output", json!({"id": id, "wait": 0})),
    ]);
    let point = s.point().await;
    point.extends(&seen);
    assert_eq!(point.tools, tools);
    let text = point.last();
    assert!(
        text.contains(&format!("{id} shell `build` is running for ")),
        "{text}"
    );
    assert!(text.contains("한 줄\\nhalf"), "{text}");
    assert!(
        text.contains("Nothing in the background is called"),
        "{text}"
    );
    assert!(text.contains("invalid arguments"), "{text}");

    // Waiting ends with the command, and then nothing repeats the news.
    let seen = point.messages.clone();
    point.call("wait", "task_output", json!({"id": id, "wait": 60}));
    build
        .end
        .send_replace(Some(ActResult::Completed("built".into())));
    let point = s.point().await;
    point.extends(&seen);
    let text = point.last();
    assert!(
        text.contains("finished after ") && text.contains("built"),
        "{text}"
    );
    assert!(!text.contains("Background "), "{text}");
    point.say("done");
    s.answered("done").await;
    assert!(!build.stopped.load(SeqCst));
    assert_eq!(s.shell.launched.lock().unwrap().len(), 1);
    s.close().await;
}

#[tokio::test]
async fn an_early_error_stays_in_the_short_output_of_a_command_in_the_background() {
    const CAUSE: &str = "error: the harbour gate is missing";
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("build").await;
    let build = s.shell.fake("build");
    let noise = |from: usize, to: usize| -> String {
        (from..to).map(|n| format!("step {n} is done\n")).collect()
    };
    let log = format!("{}{CAUSE}\n{}", noise(0, 300), noise(300, 3000));
    build.output.push(log.as_bytes());
    point.call("look", "task_output", json!({"id": id}));
    let point = s.point().await;
    let text = point.last();
    assert!(
        text.contains(CAUSE) && text.contains("step 2999 is done"),
        "{text}"
    );
    assert!(!text.contains("step 1000 is done") && text.len() < 10 * 1024);
    assert!(text.contains("Only errors and the end of the output are shown."));
    // The same holds once it has ended.
    build.end.send_replace(Some(ActResult::Failed(log.clone())));
    point.call("again", "task_output", json!({"id": id, "wait": 60}));
    let point = s.point().await;
    let text = point.last();
    assert!(
        text.contains(CAUSE) && text.contains("step 2999 is done"),
        "{text}"
    );
    assert!(!text.contains("step 1000 is done"));
    point.say("It failed.");
    s.answered("It failed.").await;
    s.close().await;
}

#[tokio::test]
async fn a_command_outlives_its_turn_and_the_next_request_tells_how_it_ended() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("build").await;
    point.say("It builds.");
    s.answered("It builds.").await;
    let build = s.shell.fake("build");
    assert!(!build.stopped.load(SeqCst));
    build
        .end
        .send_replace(Some(ActResult::Failed("secret words\nexit 1".into())));
    // Another command leaves no doubt that the driver has seen the end.
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.say("and now?").await;
    let point = s.point().await;
    let text = point.last();
    assert!(
        text.contains(&format!("Background {id} failed after ")),
        "{text}"
    );
    // The words of a command stay where a withdrawal finds them.
    assert!(!text.contains("secret words"), "{text}");
    point.call("look", "task_output", json!({"id": id}));
    let point = s.point().await;
    assert!(point.last().contains("secret words"));
    assert_eq!(
        json!(point.messages)
            .to_string()
            .matches("Background task-")
            .count(),
        1
    );
    point.say("It failed.");
    s.answered("It failed.").await;
    s.close().await;
}

#[tokio::test]
async fn nothing_in_the_background_outlives_a_stop_or_the_session() {
    for close in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
        let (point, _) = s.start("serve").await;
        let (point, _) = {
            point.call(
                "two",
                "shell",
                json!({"command": "watch", "background": true}),
            );
            let point = s.point().await;
            (point, ())
        };
        // One while the model works, the other while nothing does.
        if close {
            point.say("both run");
            s.answered("both run").await;
        }
        let (serve, watch) = (s.shell.fake("serve"), s.shell.fake("watch"));
        assert!(!serve.stopped.load(SeqCst) && !watch.stopped.load(SeqCst));
        if !close {
            assert_eq!(s.live.stop().await, Ok(psys_runtime::Stopped::Stopped));
            assert!(serve.stopped.load(SeqCst) && watch.stopped.load(SeqCst));
        }
        s.close().await;
        assert!(serve.stopped.load(SeqCst) && watch.stopped.load(SeqCst));

        // The journal knows that both have ended, so nothing is left to recover.
        let mut s = Scene::open(dir.path(), How::Resume, None).await;
        assert_eq!(s.shell.reopened.lock().unwrap().len(), 0);
        s.say("what runs?").await;
        let point = s.point().await;
        assert_eq!(
            point.last().matches("was stopped").count(),
            2,
            "{}",
            point.last()
        );
        point.say("nothing");
        s.answered("nothing").await;
        s.close().await;
    }
}

#[tokio::test]
async fn an_idle_session_can_stop_what_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, _) = s.start("serve").await;
    point.say("runs");
    s.answered("runs").await;
    assert_eq!(s.live.stop().await, Ok(psys_runtime::Stopped::Stopped));
    assert!(s.shell.fake("serve").stopped.load(SeqCst));
    s.say("go on").await;
    let point = s.point().await;
    assert!(point.last().contains("was stopped"), "{}", point.last());
    point.say("ok");
    s.answered("ok").await;
    s.close().await;
}

#[tokio::test]
async fn a_command_that_will_not_end_holds_back_other_acts() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("serve").await;
    s.shell.stubborn.store(true, SeqCst);
    point.call("end", "task_stop", json!({"id": id}));
    let point = s.point().await;
    assert!(
        point.last().contains("outcome is unknown"),
        "{}",
        point.last()
    );
    // The fake reports it gone when it is looked up again.
    point.call("next", "shell", json!({"command": "next"}));
    s.launched(2).await;
    assert!(!s.shell.reopened.lock().unwrap().is_empty());
    let next = s.shell.fake("next");
    next.end
        .send_replace(Some(ActResult::Completed("ok".into())));
    s.point().await.say("ok");
    s.answered("ok").await;
    s.close().await;
}

#[tokio::test]
async fn new_words_leave_a_background_command_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("serve").await;
    // The model waits for it when the person speaks.
    point.call("wait", "task_output", json!({"id": id, "wait": 60}));
    s.until(|kind| {
        matches!(kind, EventKind::ToolStarted { call_id, .. } if call_id == "wait").then_some(())
    })
    .await;
    s.say("leave it").await;
    let point = s.point().await;
    assert!(point.last().contains("leave it"), "{}", point.last());
    assert!(!s.shell.fake("serve").stopped.load(SeqCst));
    point.call("end", "task_stop", json!({"id": id}));
    let point = s.point().await;
    assert!(point.last().contains("was stopped"), "{}", point.last());
    assert!(s.shell.fake("serve").stopped.load(SeqCst));
    point.say("stopped it");
    s.answered("stopped it").await;
    s.close().await;
}

#[tokio::test]
async fn planning_ends_the_commands_it_would_not_allow() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, _) = s.start("serve").await;
    point.say("runs");
    s.answered("runs").await;
    s.plan.store(true, SeqCst);
    s.say("plan now").await;
    let point = s.point().await;
    assert!(s.shell.fake("serve").stopped.load(SeqCst));
    point.call(
        "again",
        "shell",
        json!({"command": "serve", "background": true}),
    );
    let point = s.point().await;
    assert!(point.last().contains("Blocked"), "{}", point.last());
    assert_eq!(s.shell.launched.lock().unwrap().len(), 1);
    point.say("planned");
    s.answered("planned").await;
    s.close().await;
}

#[tokio::test]
async fn a_crash_leaves_an_unknown_outcome_that_is_not_repeated_unasked() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (point, id) = s.start("./send.sh").await;
    point.say("sending");
    s.answered("sending").await;
    // What a host that dies here leaves behind.
    let crash = tempfile::tempdir().unwrap();
    copy(&dir.path().join("chat"), &crash.path().join("chat"));
    let receipt = s.shell.launched.lock().unwrap()[0].clone();
    s.close().await;

    let mut s = Scene::open(crash.path(), How::Resume, None).await;
    assert_eq!(*s.shell.reopened.lock().unwrap(), [receipt.identity]);
    s.say("did it go out?").await;
    let point = s.point().await;
    let text = point.last();
    assert!(
        text.contains(&format!(
            "Background {id} was interrupted and its outcome is unknown."
        )),
        "{text}"
    );
    point.call(
        "again",
        "shell",
        json!({"command": "./send.sh", "timeout": 9}),
    );
    let (question, reason) = s
        .until(|kind| match kind {
            EventKind::Question { id, reason, .. } => Some((*id, *reason)),
            EventKind::ToolStarted { call, .. } => panic!("{} ran unasked", call.args),
            _ => None,
        })
        .await;
    assert_eq!(reason, Reason::Unknown);
    s.live
        .answer(question, psys_runtime::Decision::No)
        .await
        .unwrap();
    s.point().await.say("not again");
    s.answered("not again").await;
    assert_eq!(s.shell.launched.lock().unwrap().len(), 0);
    s.close().await;

    // A second opening neither looks for it nor tells it again.
    let mut s = Scene::open(crash.path(), How::Resume, None).await;
    assert_eq!(s.shell.reopened.lock().unwrap().len(), 0);
    s.say("hello").await;
    let point = s.point().await;
    assert_eq!(
        json!(point.messages)
            .to_string()
            .matches("was interrupted and its outcome")
            .count(),
        1
    );
    point.say("hi");
    s.answered("hi").await;
    s.close().await;
}

fn copy(from: &Path, to: &Path) {
    if from.is_file() {
        std::fs::copy(from, to).unwrap();
        return;
    }
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        copy(&entry.path(), &to.join(entry.file_name()));
    }
}

#[tokio::test]
async fn a_foreground_command_shows_its_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    s.point()
        .await
        .call("test", "shell", json!({"command": "test"}));
    s.until(|kind| matches!(kind, EventKind::ToolStarted { .. }).then_some(()))
        .await;
    s.launched(1).await;
    let test = s.shell.fake("test");
    test.output.push(b"one\n\x1b[31mtwo\x1b[0m\nthree\n");
    let lines = s
        .until(|kind| match kind {
            EventKind::ToolProgress {
                call_id,
                lines,
                quiet: None,
            } if call_id == "test" => Some(lines.clone()),
            _ => None,
        })
        .await;
    assert_eq!(lines, ["two", "three"]);
    test.end
        .send_replace(Some(ActResult::Completed("ok".into())));
    s.point().await.say("passed");
    s.answered("passed").await;
    s.close().await;
}
