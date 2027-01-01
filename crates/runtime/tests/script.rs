// SPDX-License-Identifier: AGPL-3.0-only
//! A program's calls meet the same rules, journal and stop as a model's, and
//! only its end reaches the session that wrote it. The programs are scripted
//! here. `psys-tools` tests the worker that runs real ones.
#[expect(dead_code)]
mod common;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    script::{
        MAX_BATCH, RunningScript, ScriptCall, ScriptReply, ScriptStep, Scripts, StoreChanges,
        Stored,
    },
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{CODE_TOOL, EventKind, How as Open, Icarus, Live, Parts, WorkerReceipt};
use psys_session_journal::{
    Begun, Sessions,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::*;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

/// Reads and `stow` are free, `sail` needs the person, `sink` is forbidden.
struct Policy;
impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        match call.tool.as_str() {
            "sink" => Some(false),
            "sail" => yes.then_some(true),
            _ => Some(true),
        }
    }
}

fn classify(name: &str) -> Kind {
    match name {
        "delegate" | CODE_TOOL => Kind::Child,
        "look" | "wait" => Kind::Read,
        _ => Kind::Outward,
    }
}

/// `look` answers at length, `lose` leaves its outcome open, `spill` fails, `wait` ends the second time.
#[derive(Default)]
struct Dock {
    launched: Mutex<Vec<String>>,
    running: AtomicUsize,
    most: AtomicUsize,
    waits: AtomicUsize,
    waiting: Notify,
}
#[derive(Clone)]
struct Hands(Arc<Dock>);
struct Job(Arc<Dock>, String, String);

const PAYLOAD: &str = "raw payload";

impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let (tool, args) = (begun.call().tool.clone(), begun.call().args.clone());
        self.0.launched.lock().unwrap().push(tool.clone());
        let job = Job(self.0.clone(), tool, args);
        Box::pin(async move { Ok(Box::new(job) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}
impl Pending for Job {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [3; 16],
        }
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}
impl Running for Job {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            let now = self.0.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.most.fetch_max(now, Ordering::SeqCst);
            // A read that a restart cut is read again, and then it ends.
            if self.1 == "wait" && self.0.waits.fetch_add(1, Ordering::SeqCst) == 0 {
                self.0.waiting.notify_one();
                std::future::pending::<()>().await;
            }
            // Each start is recorded on disk first, which is slow on macOS. Reads
            // that run together must still meet.
            let length = if self.1 == "look" { 200 } else { 20 };
            tokio::time::sleep(Duration::from_millis(length)).await;
            self.0.running.fetch_sub(1, Ordering::SeqCst);
            match self.1.as_str() {
                "lose" => ActResult::Unknown,
                "spill" => ActResult::Failed("exit 1".into()),
                "look" => ActResult::Completed(format!("{PAYLOAD} {} ", self.2).repeat(100)),
                _ => ActResult::Completed("stowed".into()),
            }
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

/// Proposes each batch in turn, then ends with what `last` makes of all replies.
#[derive(Clone)]
struct Program {
    batches: Vec<Vec<ScriptCall>>,
    last: fn(&[ScriptReply]) -> ScriptStep,
    seen: Arc<Mutex<Vec<ScriptReply>>>,
    ended: Arc<AtomicUsize>,
}

impl Program {
    fn new(batches: &[&[&str]], last: fn(&[ScriptReply]) -> ScriptStep) -> Self {
        let calls = |batch: &&[&str]| {
            let call = |(at, tool): (usize, &&str)| ScriptCall {
                tool: (*tool).into(),
                args: Json(format!(r#"{{"at":{at}}}"#)),
            };
            batch.iter().enumerate().map(call).collect()
        };
        Self {
            batches: batches.iter().map(calls).collect(),
            last,
            seen: Arc::default(),
            ended: Arc::default(),
        }
    }
    fn seen(&self) -> Vec<ScriptReply> {
        self.seen.lock().unwrap().clone()
    }
}

impl Scripts for Program {
    fn start(&self, code: &str, _: Stored) -> Result<Box<dyn RunningScript>, String> {
        assert_eq!(code, CODE);
        Ok(Box::new(Run(self.clone(), 0)))
    }
}

struct Run(Program, usize);
impl RunningScript for Run {
    fn next(&mut self, replies: Vec<ScriptReply>) -> BoxFuture<'_, ScriptStep> {
        Box::pin(async move {
            self.0.seen.lock().unwrap().extend(replies);
            self.1 += 1;
            match self.0.batches.get(self.1 - 1) {
                Some(batch) => ScriptStep::Calls(batch.clone()),
                None => (self.0.last)(&self.0.seen()),
            }
        })
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        self.0.ended.fetch_add(1, Ordering::SeqCst);
    }
}

const CODE: &str = "return 'the program itself';";

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// Runs the program, then answers. Keeps every request it gets.
#[derive(Default)]
struct Captain(Mutex<Vec<String>>);
impl Model for Captain {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut requests = self.0.lock().unwrap();
            requests.push(String::from_utf8(wire.bytes.clone()).unwrap());
            let pieces = if requests.len() == 1 {
                let call = Block::Call {
                    id: "batch".into(),
                    item_id: None,
                    tool: CODE_TOOL.into(),
                    args: Json(serde_json::json!({ "code": CODE }).to_string()),
                };
                vec![Piece::Block(call), Piece::End(Stop::Calls)]
            } else {
                vec![Piece::Text("finished".into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("harbor", "keeper", "captain").unwrap(),
        name: "watch".into(),
    }
}

fn opening(dir: &Path) -> Opening {
    let mut tools: Vec<_> = ["look", "wait", "stow", "lose", "spill", "sail", "sink"]
        .map(|name| Tool {
            name: name.into(),
            about: format!("Use {name}."),
            schema: Json(r#"{"type":"object"}"#.into()),
        })
        .into();
    tools.push(psys_runtime::delegate_tool());
    tools.push(psys_runtime::code_tool(false));
    Opening {
        affinity: parent(),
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
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: tools.iter().map(|t| t.name.clone()).collect(),
            limits: Limits {
                // Fewer than the batches of some programs here.
                turns: 3,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 60_000,
            },
        },
        tools,
    }
}

struct Scene {
    dir: tempfile::TempDir,
    db: Sessions,
    dock: Arc<Dock>,
    model: Arc<Captain>,
    program: Program,
}

impl Scene {
    fn new(program: Program) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            db: Sessions::at(dir.path().join("sessions")),
            dir,
            dock: Arc::default(),
            model: Arc::default(),
            program,
        }
    }

    async fn open(&self, how: Open) -> Live {
        let sessions = self.db.clone();
        let gate = Gate::new(Box::new(Policy));
        let mut parts = Parts::new(self.model.clone(), gate, move |key| {
            match sessions.resume(key) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => sessions.create(key),
                other => other,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        let hands = Hands(self.dock.clone());
        parts.classify = classify;
        parts.hands = Some(Arc::new(hands.clone()));
        parts.child_hands = Some(Arc::new(move |_, _| Ok(Arc::new(hands.clone()))));
        parts.scripts = Some(Arc::new(self.program.clone()));
        let first = matches!(how, Open::Create).then(|| ("start".into(), Delivery::Immediate));
        Icarus::new(parts)
            .open(parent(), opening(self.dir.path()), how, first)
            .await
            .unwrap()
    }

    /// Let the parent finish, and return how the program ended.
    async fn finish(&self, live: Live) -> ChildSettled {
        let mut events = live.events_after(0);
        let end = async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { answer, .. } => break answer,
                    EventKind::Failure(cause) => panic!("{cause}"),
                    EventKind::Question { .. } => panic!("a program asked the person"),
                    _ => {}
                }
            }
        };
        // Only a run that hangs takes this long.
        let answer = timeout(Duration::from_secs(60), end).await.unwrap();
        assert_eq!(answer.as_deref(), Some("finished"));
        live.close().await.unwrap();
        let mut ends = Vec::new();
        let items = self.db.entries(&parent()).unwrap().items;
        assert_eq!(WorkerReceipt::started(&items).count(), 0);
        for item in items {
            match item.event {
                Entry::ChildSettled(end) => ends.push(end),
                Entry::ChildStarted(start) => {
                    assert!(!start.grant.tools.iter().any(|t| classify(t) == Kind::Child));
                }
                _ => {}
            }
        }
        assert_eq!(ends.len(), 1);
        ends.pop().unwrap()
    }

    async fn run(program: Program) -> (Self, ChildSettled) {
        let scene = Self::new(program);
        let live = scene.open(Open::Create).await;
        let end = scene.finish(live).await;
        (scene, end)
    }

    fn launched(&self) -> Vec<String> {
        self.dock.launched.lock().unwrap().clone()
    }

    /// The last request, which holds everything the parent ever saw.
    fn context(&self) -> String {
        self.model.0.lock().unwrap().last().unwrap().clone()
    }
}

fn summary(replies: &[ScriptReply]) -> ScriptStep {
    let good = replies.iter().filter(|r| r.ok).count();
    ScriptStep::Done {
        output: format!("{good} good"),
        store: StoreChanges::default(),
    }
}

#[tokio::test]
async fn reads_run_together_and_only_the_summary_reaches_the_parent() {
    let program = Program::new(&[&["look"; 6]], |replies| {
        assert!(replies.iter().all(|r| r.ok && r.text.contains(PAYLOAD)));
        assert!(replies[4].text.contains(r#"{"at":4}"#), "kept in order");
        assert!(replies[4].text.ends_with(' '), "kept as the tool gave it");
        summary(replies)
    });
    let (scene, end) = Scene::run(program).await;
    assert_eq!((end.how, end.result.as_str()), (ChildHow::Done, "6 good"));
    assert_eq!(scene.launched().len(), 6);
    assert!(scene.dock.most.load(Ordering::SeqCst) > 1);
    let context = scene.context();
    assert!(context.contains("6 good") && !context.contains(PAYLOAD));
    // The program needed no model of its own.
    assert_eq!(scene.model.0.lock().unwrap().len(), 2);
    assert_eq!(scene.program.ended.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn changes_run_one_by_one_over_more_steps_than_a_model_has() {
    let (scene, end) = Scene::run(Program::new(&[&["stow"; 3][..]; 5], summary)).await;
    assert_eq!((end.how, end.result.as_str()), (ChildHow::Done, "15 good"));
    assert_eq!(scene.dock.most.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_program_has_no_more_authority_than_its_author() {
    let batch = ["sink", "sail", CODE_TOOL, "delegate", "teleport", "look"];
    let (scene, end) = Scene::run(Program::new(&[&batch], summary)).await;
    assert_eq!(end.how, ChildHow::Done);
    assert_eq!(end.result, "1 good\n\n[5 of 6 tool calls did not succeed.]");
    assert_eq!(scene.launched(), ["look"]);
    let seen = scene.program.seen();
    assert!(seen[..5].iter().all(|r| !r.ok && !r.uncertain));
    let says = |at: usize, words: &str| {
        assert!(seen[at].text.contains(words), "{at}: {}", seen[at].text);
    };
    says(1, "Make it directly.");
    says(2, "A program cannot run another one.");
    says(
        4,
        "can use these tools: look, wait, stow, lose, spill, sail, sink.",
    );
    let fault = |at: usize| seen[at].fault.as_ref().unwrap();
    for at in 0..5 {
        assert_eq!(fault(at).effect_started, Some(false), "{at}");
    }
    assert_eq!(fault(1).code, "needs_approval");
    assert!(fault(1).next_step.contains("directly"), "{:?}", fault(1));
    assert!(!fault(4).retryable && !fault(4).next_step.is_empty());
}

#[tokio::test]
async fn a_program_learns_to_run_a_command_in_the_foreground() {
    let mut program = Program::new(&[&["shell"]], summary);
    program.batches[0][0].args = Json(r#"{"command":"make","background":true}"#.into());
    let (scene, _) = Scene::run(program).await;
    let seen = scene.program.seen();
    assert!(seen[0].text.contains("without background"), "{seen:?}");
    let fault = seen[0].fault.as_ref().unwrap();
    assert_eq!(fault.next_step, "Call it again without background.");
    assert!(scene.launched().is_empty());
}

#[tokio::test]
async fn an_uncertain_change_is_named_even_if_the_program_hides_it() {
    let program = Program::new(&[&["lose"], &["stow"]], |_| ScriptStep::Done {
        output: "all fine".into(),
        store: StoreChanges::default(),
    });
    let (scene, end) = Scene::run(program).await;
    assert_eq!(end.how, ChildHow::Unknown);
    assert!(end.result.starts_with("all fine"), "{}", end.result);
    assert!(end.result.contains("check before you repeat them:\n- lose"));
    let seen = scene.program.seen();
    assert!(seen[0].uncertain && !seen[0].ok && !seen[1].uncertain);
}

#[tokio::test]
async fn a_failed_program_names_the_changes_it_made() {
    let program = Program::new(&[&["stow", "look", "spill"]], |_| ScriptStep::Failed {
        reason: "x is not defined".into(),
        output: "half".into(),
    });
    let (_, end) = Scene::run(program).await;
    assert_eq!(end.how, ChildHow::Failed);
    for part in [
        "x is not defined",
        "already made:\n- stow",
        "changed something first:\n- spill",
        "half",
    ] {
        assert!(end.result.contains(part), "{}", end.result);
    }
    assert!(!end.result.contains("- look"));
}

#[tokio::test]
async fn a_program_makes_as_many_calls_as_its_work_needs() {
    // More calls than the 128 that were once the most, in more turns than that as well.
    let batch = ["look"; MAX_BATCH];
    for (batches, calls) in [(vec![&batch[..]; 9], 144), (vec![&["stow"][..]; 140], 140)] {
        let (scene, end) = Scene::run(Program::new(&batches, summary)).await;
        assert_eq!(end.how, ChildHow::Done, "{}", end.result);
        assert_eq!(scene.launched().len(), calls);
        let seen = scene.program.seen();
        assert_eq!(seen.len(), calls);
        assert!(seen.iter().all(|reply| reply.ok));
    }
}

#[tokio::test]
async fn a_program_whose_steps_all_fail_ends_and_one_success_lets_it_go_on() {
    let (scene, end) = Scene::run(Program::new(&[&["spill"][..]; 80], summary)).await;
    assert_eq!(end.how, ChildHow::Failed);
    assert!(end.result.contains("last 50 steps"), "{}", end.result);
    assert_eq!(scene.launched().len(), 50);
    assert_eq!(scene.program.ended.load(Ordering::SeqCst), 1);

    let mut batches = vec![&["spill"][..]; 80];
    batches[40] = &["look"];
    let (scene, end) = Scene::run(Program::new(&batches, summary)).await;
    assert_eq!(end.how, ChildHow::Done, "{}", end.result);
    assert_eq!(scene.launched().len(), 80);
}

#[tokio::test]
async fn a_stop_ends_the_program_and_its_calls() {
    let scene = Scene::new(Program::new(&[&["wait"]], summary));
    let live = scene.open(Open::Create).await;
    let waiting = scene.dock.waiting.notified();
    timeout(Duration::from_secs(10), waiting).await.unwrap();
    timeout(Duration::from_secs(10), live.stop())
        .await
        .unwrap()
        .unwrap();
    live.close().await.unwrap();
    assert_eq!(scene.program.ended.load(Ordering::SeqCst), 1);
    assert!(scene.program.seen().is_empty());
}

#[tokio::test]
async fn a_program_does_not_start_again_after_a_restart() {
    let scene = Scene::new(Program::new(&[&["stow"], &["wait"]], summary));
    let live = scene.open(Open::Create).await;
    let waiting = scene.dock.waiting.notified();
    timeout(Duration::from_secs(10), waiting).await.unwrap();
    live.close().await.unwrap();
    drop(live);

    let live = scene.open(Open::Resume).await;
    let end = scene.finish(live).await;
    assert_eq!(end.how, ChildHow::Failed);
    assert!(end.result.contains("restarted"), "{}", end.result);
    assert!(end.result.contains("- stow"), "{}", end.result);
    let launched = scene.launched();
    assert_eq!(launched.iter().filter(|tool| *tool == "stow").count(), 1);
}
