// SPDX-License-Identifier: AGPL-3.0-only
//! External tool servers inside a running session. Only the model is scripted.
//! The server is a real program on this computer.
use psys_kit::{
    boundary::Workspace,
    code_mode,
    external::{CALL, External, FIND, Link, Server},
    hands::{self, PlanMode},
};
use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    script::{RunningScript, ScriptCall, ScriptReply, ScriptStep, Scripts, Stored},
    store::StoreError,
    wire,
};
use psys_runtime::{Decision, EventKind, Events, How as Open, Icarus, Live, Parts};
use psys_session_journal::Sessions;
use psys_types::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../tools/tests/fixtures/mcp_server.py"
);

/// Plays one reply for each request and keeps the bytes it was sent.
#[derive(Default)]
struct Script {
    replies: Mutex<std::collections::VecDeque<Vec<Piece>>>,
    sent: Mutex<Vec<Value>>,
}
struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire::wire(request, Format::Messages, "harbor")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let body = serde_json::from_slice(&wire.bytes).unwrap();
            self.sent.lock().unwrap().push(body);
            let reply = self.replies.lock().unwrap().pop_front().unwrap();
            Ok(Box::new(Reply(reply.into_iter())) as Box<dyn Answering>)
        })
    }
}

/// Proposes these batches of external calls and keeps every reply.
#[derive(Clone, Default)]
struct Program {
    batches: Vec<Vec<ScriptCall>>,
    seen: Arc<Mutex<Vec<ScriptReply>>>,
}
impl Program {
    fn then(mut self, count: usize, tool: &str, args: Value) -> Self {
        let args = Json(json!({"name":tool,"arguments":args}).to_string());
        let tool = CALL.into();
        self.batches.push(vec![ScriptCall { tool, args }; count]);
        self
    }
}
impl Scripts for Program {
    fn start(&self, _: &str, _: Stored) -> Result<Box<dyn RunningScript>, String> {
        Ok(Box::new(self.clone()))
    }
}
impl RunningScript for Program {
    fn next(&mut self, replies: Vec<ScriptReply>) -> BoxFuture<'_, ScriptStep> {
        Box::pin(async {
            self.seen.lock().unwrap().extend(replies);
            if self.batches.is_empty() {
                let output = "ended".into();
                let store = Default::default();
                return ScriptStep::Done { output, store };
            }
            ScriptStep::Calls(self.batches.remove(0))
        })
    }
}

fn call(tool: &str, args: Value) -> Vec<Piece> {
    let block = Block::Call {
        id: "act".into(),
        item_id: None,
        tool: tool.into(),
        args: Json(args.to_string()),
    };
    vec![Piece::Block(block), Piece::End(Stop::Calls)]
}

fn through(tool: &str, args: Value) -> Vec<Piece> {
    call(CALL, json!({"name":tool,"arguments":args}))
}

fn done() -> Vec<Piece> {
    vec![Piece::Text("done".into()), Piece::End(Stop::Done)]
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("harbor", "keeper", "captain").unwrap(),
        name: "watch".into(),
    }
}

fn server(dir: &Path, more: usize) -> Server {
    let log = dir.join("log").display().to_string();
    let script = format!("FIXTURE_TOOLS={more} exec python3 \"$0\" \"$1\"");
    let link = Link::Stdio {
        command: "sh".into(),
        args: vec!["-c".into(), script, FIXTURE.into(), log],
        env: vec![],
    };
    Server {
        about: "Work at the pier".into(),
        ..Server::new("pier", link)
    }
}

struct Scene {
    dir: tempfile::TempDir,
    model: Arc<Script>,
    live: Live,
    events: Events,
}

impl Scene {
    async fn open(replies: Vec<Vec<Piece>>, change: impl Fn(&mut Server)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::open_in(dir, replies, change).await
    }

    async fn open_in(
        dir: tempfile::TempDir,
        replies: Vec<Vec<Piece>>,
        change: impl Fn(&mut Server),
    ) -> Self {
        Self::assemble(dir, replies, change, (&[], None)).await
    }

    /// Also allow these tools ahead of time and let the model run this program.
    async fn assemble(
        dir: tempfile::TempDir,
        replies: Vec<Vec<Piece>>,
        change: impl Fn(&mut Server),
        (allow, program): (&[&str], Option<Program>),
    ) -> Self {
        let model = Arc::new(Script {
            replies: Mutex::new(replies.into()),
            ..Script::default()
        });
        let mut server = server(dir.path(), 200);
        change(&mut server);
        let external = External::new(vec![server], dir.path()).unwrap();
        // macOS reaches its temporary folder through a link.
        let mut opening = opening(&dir.path().canonicalize().unwrap());
        let db = Sessions::at(dir.path().join("sessions"));
        let items = db.entries(&key()).map(|entries| entries.items);
        let items = items.unwrap_or_default();
        let absent = external.offer(&mut opening, &items).await;
        assert!(absent.is_empty(), "{absent:?}");
        let how = if items.is_empty() {
            Open::Create
        } else {
            Open::Resume
        };
        if program.is_some() {
            code_mode::offer(&mut opening, code_mode::program_tool);
        }
        let read_only = external.read_only();
        // A product that wants to approve these two.
        let workspace = Workspace::at(dir.path()).unwrap();
        let gate = hands::external_gate(
            key(),
            allow.iter().map(|&tool| tool.into()).collect(),
            PlanMode::default(),
            None,
            Some(workspace.with_asking(&["pier__paint_boat", "pier__vanish"])),
            read_only.clone(),
        );
        let mut parts = Parts::new(model.clone(), gate, move |key| {
            match db.resume(key) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => db.create(key),
                other => other,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        parts.classify = hands::classify;
        parts.classify_call = Some(Arc::new(move |tool, args| read_only.kind(tool, args)));
        parts.hands = Some(external.alone(key()));
        parts.child_tools = hands::worker_tool;
        if let Some(program) = program {
            external.serve_programs(&mut parts);
            parts.scripts = Some(Arc::new(program));
        }
        let live = Icarus::new(parts)
            .open(key(), opening, how, None)
            .await
            .unwrap();
        Self {
            events: live.events(),
            dir,
            model,
            live,
        }
    }

    /// Say something and return the tools that needed an answer.
    async fn say(&mut self, decision: Decision) -> Vec<Call> {
        let said = self.live.say("go", Delivery::Immediate);
        said.await.unwrap();
        let mut asked = Vec::new();
        let turn = async {
            loop {
                match self.events.recv().await.unwrap().kind {
                    EventKind::Question { id, call, .. } => {
                        asked.push(call);
                        self.live.answer(id, decision).await.unwrap();
                    }
                    EventKind::Ended { .. } => break,
                    EventKind::Failure(cause) => panic!("{cause}"),
                    _ => {}
                }
            }
        };
        let limit = Duration::from_secs(30);
        tokio::time::timeout(limit, turn).await.unwrap();
        asked
    }

    /// Let the model call `wait`. Returns the server's process and the one it started.
    async fn start_waiting(&mut self) -> [u64; 2] {
        let said = self.live.say("go", Delivery::Immediate);
        said.await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let messages = self.messages();
            let find = |field: &str| messages.iter().find_map(|m| m[field].as_u64());
            if let (Some(server), Some(child)) = (find("started"), find("waiting")) {
                break [server, child];
            }
            assert!(Instant::now() < deadline, "the call never started");
            let next = tokio::time::timeout(Duration::from_millis(10), self.events.recv());
            if let Ok(Some(event)) = next.await
                && let EventKind::Question { id, .. } = event.kind
            {
                self.live.answer(id, Decision::Yes).await.unwrap();
            }
        }
    }

    fn messages(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        lines.collect()
    }

    fn reached(&self) -> Vec<String> {
        let calls = self.messages().into_iter();
        let calls = calls.filter(|m| m["method"] == "tools/call");
        calls
            .map(|m| m["params"]["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn sent(&self) -> Vec<Value> {
        self.model.sent.lock().unwrap().clone()
    }

    /// The recorded end of every tool call.
    fn ends(&self) -> Vec<(How, String)> {
        let db = Sessions::at(self.dir.path().join("sessions"));
        let items = db.entries(&key()).unwrap().items.into_iter();
        let ends = items.filter_map(|item| match item.event {
            Entry::ToolResult { how, text, .. } => Some((how, text)),
            _ => None,
        });
        ends.collect()
    }
}

fn opening(dir: &Path) -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "captain".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("harbor".into()),
        fixed: "Keep the harbor.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.display().to_string(),
            tools: vec![],
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 60_000,
            },
        },
        tools: vec![],
    }
}

fn running(pid: u64) -> bool {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

#[tokio::test(flavor = "multi_thread")]
async fn finding_tools_leaves_the_opening_and_the_tool_list_as_they_were() {
    let replies = vec![
        call(FIND, json!({"query":"paint a boat"})),
        through("pier__paint_boat", json!({"color":"red"})),
        done(),
        call(FIND, json!({"query":"extra_199"})),
        done(),
    ];
    let mut scene = Scene::open(replies, |_| {}).await;
    let asked = scene.say(Decision::Yes).await;
    // The lookup changes nothing and needs no answer. The call does.
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].tool, CALL);
    assert!(scene.say(Decision::Yes).await.is_empty());
    scene.live.close().await.unwrap();

    let sent = scene.sent();
    assert_eq!(sent.len(), 5);
    for body in &sent {
        assert_eq!(body["tools"].to_string(), sent[0]["tools"].to_string());
        assert_eq!(body["system"].to_string(), sent[0]["system"].to_string());
    }
    // Two hundred tools cost two short definitions.
    assert_eq!(sent[0]["tools"].as_array().unwrap().len(), 2);
    assert!(sent[0]["tools"].to_string().len() < 2_200);
    assert!(!sent[0]["tools"].to_string().contains("paint_boat"));
    // Each request only adds to the one before it.
    let turns = |body: &Value| body["messages"].as_array().unwrap().clone();
    let texts = |body: &Value| -> Vec<String> {
        let turns = turns(body).into_iter();
        turns
            .flat_map(|turn| turn["content"].as_array().unwrap().clone())
            .map(|mut block| {
                // The mark that moves with the cached end is no content.
                block.as_object_mut().unwrap().remove("cache_control");
                block.to_string()
            })
            .collect()
    };
    for pair in sent.windows(2) {
        assert!(texts(&pair[1]).starts_with(&texts(&pair[0])));
    }
    assert!(
        turns(&sent[1])
            .last()
            .unwrap()
            .to_string()
            .contains("color")
    );
    let ends = scene.ends();
    assert!(
        ends[0]
            .1
            .contains("pier__paint_boat(a: {color?: string}): unknown")
    );
    assert_eq!(ends[1], (How::Done, "Painted it red.".into()));
    assert!(ends[2].1.contains("pier__extra_199"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_calls_a_tool_that_changes_something_as_often_as_it_needs() {
    let red = || json!({"color":"red"});
    let program = Program::default()
        .then(16, "pier__paint_boat", red())
        .then(1, "pier__paint_boat", red())
        .then(1, "pier__extra_1", json!({}))
        // Known to change nothing, so only the total limit holds.
        .then(16, "pier__boats", json!({}))
        .then(4, "pier__boats", json!({}))
        // Nobody allowed this one.
        .then(1, "pier__vanish", json!({}))
        .then(1, "pier__refuse", json!({}));
    let seen = program.seen.clone();
    let replies = vec![call("run_code", json!({"code":"return 1"})), done()];
    let allow = ["pier__paint_boat", "pier__extra_1", "pier__refuse"];
    let mut scene = Scene::assemble(
        tempfile::tempdir().unwrap(),
        replies,
        |server| server.read_only = vec!["boats".into()],
        (&allow, Some(program)),
    )
    .await;
    // The person is not asked about any of it.
    assert!(scene.say(Decision::No).await.is_empty());
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 16 + 1 + 1 + 20 + 2);
    assert!(
        seen[..17]
            .iter()
            .all(|r| r.ok && r.text == "Painted it red.")
    );
    let code = |at: usize| seen[at].fault.as_ref().unwrap().code.as_str();
    // This one is unknown to the server, which it says itself.
    assert_eq!(seen[17].fault.as_ref().unwrap().effect_started, Some(false));
    let boats = |r: &ScriptReply| r.ok && r.data.as_ref().unwrap().0.contains("gull");
    assert!(seen[18..38].iter().all(boats));
    assert_eq!(code(38), "needs_approval");
    let refused = seen[39].fault.as_ref().unwrap();
    assert_eq!(
        (refused.code.as_str(), refused.effect_started),
        ("tool_failed", None)
    );
    assert_eq!(seen[39].text, "The dock is closed.");
    let count = |tool: &str| scene.reached().iter().filter(|name| *name == tool).count();
    assert_eq!((count("paint_boat"), count("extra_1")), (17, 1));
    assert_eq!((count("boats"), count("vanish")), (20, 0));
    scene.live.close().await.unwrap();
}

#[test]
fn a_program_makes_every_external_call_of_an_open_session_and_known_ones_of_one_that_asks() {
    use psys_permission::Decision as Judged;
    let dir = tempfile::tempdir().unwrap();
    let mut server = server(dir.path(), 0);
    server.read_only = vec!["tide.lookup".into()];
    let external = External::new(vec![server], dir.path()).unwrap();
    let read_only = external.read_only();
    let child = SessionKey {
        name: "child".into(),
        ..key()
    };
    let depth = psys_kit::external::shown("pier__tide.lookup");
    let through = |tool: &str| (CALL, json!({"name":tool,"arguments":{}}).to_string());
    let judge = |open: bool, plan: bool, (tool, args): (&str, String), program: bool| {
        let plan = PlanMode::new(plan);
        let allow = vec!["pier__paint_boat".into()];
        let open = open.then(|| Workspace::at(dir.path()).unwrap());
        let gate = hands::external_gate(key(), allow, plan, None, open, read_only.clone());
        let act = Act {
            id: 1,
            rev: 1,
            kind: read_only.kind(tool, &args),
        };
        let tool = tool.into();
        let call = Call { act, tool, args };
        match program {
            true => gate.decide_program(&key(), &child, RunId(1), call),
            false => gate.decide_child(&key(), &child, RunId(1), call),
        }
    };
    // Its kind, whether a program may, and whether it may while planning.
    for (call, kind, free, planned) in [
        ((FIND, "{}".to_owned()), Kind::Read, true, true),
        (through(&depth), Kind::Read, true, true),
        ((depth.as_str(), "{}".to_owned()), Kind::Read, true, true),
        (through("pier__paint_boat"), Kind::Outward, true, false),
        (through("pier__refuse"), Kind::Outward, false, false),
        ((CALL, "not json".to_owned()), Kind::Outward, false, false),
        (("remember", "{}".to_owned()), Kind::Outward, false, false),
    ] {
        assert_eq!(read_only.kind(call.0, &call.1), kind);
        let allowed =
            |open, plan| matches!(judge(open, plan, call.clone(), true), Judged::Allowed(_));
        let asking = (allowed(false, false), allowed(false, true));
        assert_eq!(asking, (free, planned), "{call:?}");
        // An open session lets a program make each of them, except while planning. What an
        // engine does, such as remembering, is no tool of a program there either.
        let open = (allowed(true, false), allowed(true, true));
        assert_eq!(open, (call.0 != "remember", planned), "{call:?}");
        // A delegated child gets none of them, whatever was allowed.
        for (open, plan) in [(false, false), (false, true), (true, false), (true, true)] {
            let judged = judge(open, plan, call.clone(), false);
            assert!(matches!(judged, Judged::Denied));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_call_never_reaches_the_server() {
    // Under its own name, or behind the one that stands for all of them.
    for eager in [false, true] {
        let paint = json!({"color":"red"});
        let attempt = if eager {
            call("pier__paint_boat", paint)
        } else {
            through("pier__paint_boat", paint)
        };
        let replies = vec![attempt.clone(), done(), attempt, done()];
        let mut scene = Scene::open(replies, |server| server.eager = eager).await;
        assert_eq!(scene.say(Decision::No).await.len(), 1);
        assert_eq!(scene.reached(), [""; 0]);
        assert_eq!(scene.ends()[0].0, How::Blocked);
        assert_eq!(scene.say(Decision::Yes).await.len(), 1);
        assert_eq!(scene.reached(), ["paint_boat"]);
        scene.live.close().await.unwrap();
        assert_eq!(scene.sent()[0]["tools"].to_string().contains(FIND), !eager);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_long_call_leaves_no_process_and_an_open_outcome() {
    let replies = vec![
        through("pier__wait", json!({})),
        through("pier__paint_boat", json!({"color":"green"})),
        done(),
    ];
    let mut scene = Scene::open(replies, |_| {}).await;
    let pids = scene.start_waiting().await;
    assert!(pids.into_iter().all(running));
    let stopped = scene.live.stop().await.unwrap();
    assert_eq!(stopped, psys_runtime::Stopped::Stopped);
    assert!(!pids.into_iter().any(running));
    // The server had the call, so its end does not tell what the call did.
    let (how, _) = scene.ends().remove(0);
    assert_eq!(how, How::Unknown);

    // The conversation goes on, with a new server.
    while !matches!(
        scene.events.recv().await.unwrap().kind,
        EventKind::Ended { .. }
    ) {}
    scene.say(Decision::Yes).await;
    assert_eq!(scene.reached(), ["wait", "paint_boat"]);
    scene.live.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_remote_call_stays_unknown_and_does_not_hold_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut remote = Command::new("python3")
        .arg(FIXTURE)
        .arg(dir.path().join("log"))
        .arg("--http")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    let output = remote.stdout.take().unwrap();
    BufReader::new(output).read_line(&mut port).unwrap();
    let link = Link::Http {
        url: format!("http://127.0.0.1:{}/mcp", port.trim()),
        token_env: None,
    };

    let replies = vec![
        through("pier__wait", json!({})),
        through("pier__paint_boat", json!({"color":"green"})),
        done(),
    ];
    let mut scene = Scene::open_in(dir, replies, |server| server.link = link.clone()).await;
    let [server, child] = scene.start_waiting().await;
    let stopped = scene.live.stop().await.unwrap();
    assert_eq!(stopped, psys_runtime::Stopped::Stopped);
    // The server was told, but nothing shows that it gave the work up.
    assert!(running(server));
    let told = |m: &Value| m["method"] == "notifications/cancelled";
    assert!(scene.messages().iter().any(told));
    let (how, _) = scene.ends().remove(0);
    assert_eq!(how, How::Unknown);

    while !matches!(
        scene.events.recv().await.unwrap().kind,
        EventKind::Ended { .. }
    ) {}
    scene.say(Decision::Yes).await;
    assert_eq!(scene.reached(), ["wait", "paint_boat"]);
    scene.live.close().await.unwrap();
    let ended = Command::new("kill").arg(child.to_string()).status();
    assert!(ended.unwrap().success());
    remote.kill().unwrap();
    remote.wait().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_is_recorded_as_unknown_and_not_repeated() {
    let replies = vec![through("pier__vanish", json!({})), done()];
    let mut scene = Scene::open(replies, |_| {}).await;
    scene.say(Decision::Yes).await;
    let (how, text) = scene.ends().remove(0);
    assert_eq!(how, How::Unknown);
    assert!(text.contains("may have taken effect"), "{text}");
    assert_eq!(scene.reached(), ["vanish"]);

    // The same call in the other form the tool takes is still a repeat.
    let again = json!({"name":"pier__vanish","arguments":"{}"});
    (scene.model.replies.lock().unwrap()).extend([call(CALL, again), done()]);
    assert_eq!(scene.say(Decision::No).await.len(), 1);
    let db = Sessions::at(scene.dir.path().join("sessions"));
    let items = db.entries(&key()).unwrap().items;
    let mut asked = items.iter().filter_map(|item| match &item.event {
        Entry::Question { why, .. } => Some(*why),
        _ => None,
    });
    assert_eq!(asked.next_back(), Some(QuestionWhy::Unknown));
    assert_eq!(scene.reached(), ["vanish"]);
    scene.live.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_session_calls_an_eager_tool_under_its_recorded_name() {
    let replies = vec![done()];
    let mut scene = Scene::open(replies, |server| server.eager = true).await;
    scene.say(Decision::Yes).await;
    let before = scene.sent()[0]["tools"].to_string();
    assert!(before.contains("pier__tide_lookup_"));
    scene.live.close().await.unwrap();
    let Scene { dir, .. } = scene;

    // The server is no longer eager, and the session keeps what it recorded.
    let replies = vec![call("pier__paint_boat", json!({"color":"red"})), done()];
    let mut scene = Scene::open_in(dir, replies, |_| {}).await;
    scene.say(Decision::Yes).await;
    assert_eq!(scene.sent()[0]["tools"].to_string(), before);
    assert_eq!(scene.reached(), ["paint_boat"]);
    scene.live.close().await.unwrap();
}
