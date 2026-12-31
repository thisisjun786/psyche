// SPDX-License-Identifier: AGPL-3.0-only
use super::interruptions::{scenarios::scenario, settings};
use super::*;
use std::sync::{Mutex, atomic::AtomicBool};
use std::time::Instant;

const TOOLS: &[&str] = &["notify", "read", "send"];

const IDLE: Duration = Duration::from_secs(5);

struct Progress {
    step: &'static str,
    last: Instant,
    journal: Option<Arc<Counts>>,
    syncs: usize,
}

struct Clock(Mutex<Progress>);

impl Clock {
    fn step(&self, step: &'static str) {
        self.0.lock().unwrap().step = step;
    }

    fn watch(&self, counts: Arc<Counts>) {
        let mut progress = self.0.lock().unwrap();
        progress.journal = Some(counts);
        progress.syncs = 0;
    }

    fn events(&self, live: &psys_runtime::Live) -> Stream<'_> {
        Stream {
            events: live.events(),
            clock: self,
        }
    }
}

struct Stream<'a> {
    events: Events,
    clock: &'a Clock,
}

impl Stream<'_> {
    async fn recv(&mut self) -> psys_runtime::Event {
        let event = self.events.recv().await.expect("event stream closed");
        self.clock.0.lock().unwrap().last = Instant::now();
        event
    }
}

async fn next_action(events: &mut Stream<'_>) -> EventKind {
    loop {
        match events.recv().await.kind {
            EventKind::Used(_) | EventKind::Text(_) | EventKind::ToolOutput { .. } => {}
            action => return action,
        }
    }
}

// Keep the deadline independent of both the executor and the journal workers.
// Only received events and successful appends count as progress.
fn scene(run: impl AsyncFnOnce(&Clock) + Send + 'static) {
    let clock = Arc::new(Clock(Mutex::new(Progress {
        step: "starting scene",
        last: Instant::now(),
        journal: None,
        syncs: 0,
    })));
    let worker = clock.clone();
    let task = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(&worker));
    });
    while !task.is_finished() {
        let remaining = {
            let mut progress = clock.0.lock().unwrap();
            if let Some(journal) = &progress.journal {
                let syncs = journal.syncs.load(SeqCst);
                if syncs > progress.syncs {
                    progress.syncs = syncs;
                    progress.last = Instant::now();
                }
            }
            let remaining = IDLE.saturating_sub(progress.last.elapsed());
            assert!(
                !remaining.is_zero(),
                "stalled at {}: no event or journal growth for {IDLE:?} ({} syncs)",
                progress.step,
                progress.syncs
            );
            remaining
        };
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    if let Err(error) = task.join() {
        std::panic::resume_unwind(error);
    }
}

async fn crash_at_release(clock: &Clock, path: &Path) -> PathBuf {
    clock.step("open notify session");
    let (parts, counts) = scenario(path, &[&["notify"]], false);
    clock.watch(counts.clone());
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(TOOLS), How::Create, first)
        .await
        .unwrap();
    clock.step("notify release");
    let mut events = clock.events(&live);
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
    clock.step("close notify session");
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
                    "read" | "retry" => {
                        assert_eq!(
                            text,
                            "<<<TOOL_OUTPUT_DATA_ONLY>>>\nsample data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                        )
                    }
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

async fn result(events: &mut Stream<'_>, id: &'static str, expected: Outcome) {
    events.clock.step(id);
    let mut output = String::new();
    loop {
        match events.recv().await.kind {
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

#[test]
fn surviving_worker_blocks_only_outward_calls_until_it_exits() {
    scene(async |clock| {
        let dir = tempfile::tempdir().unwrap();
        let crash = crash_at_release(clock, &dir.path().join("chat")).await;
        let tree = Arc::new(Tree {
            alive: AtomicBool::new(true),
            ..Tree::default()
        });
        let reopen = || async {
            clock.step("reopen surviving worker");
            let (mut parts, _, counts) = fixture(&crash, Conversation, false);
            clock.watch(counts);
            parts.hands = Some(tree.clone());
            Icarus::new(parts)
                .open(key(), settings(TOOLS), How::Resume, None)
                .await
                .unwrap()
        };
        let live = reopen().await;
        let mut events = clock.events(&live);
        result(&mut events, "a_0", Outcome::Unknown).await;
        assert!(tree.launches.lock().unwrap().is_empty());

        clock.step("hello");
        live.say("hello", Delivery::Immediate).await.unwrap();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { answer: Some(answer), .. } if answer == "hello back"
        ));
        clock.step("read");
        live.say("read", Delivery::Immediate).await.unwrap();
        result(&mut events, "read", Outcome::Done).await;
        clock.step("before");
        live.say("before", Delivery::Immediate).await.unwrap();
        result(&mut events, "before", Outcome::Blocked).await;
        clock.step("stop with survivor");
        assert_survivor(&live.stop().await.unwrap_err().to_string());
        assert_eq!(*tree.launches.lock().unwrap(), ["read"]);
        clock.step("close before reopen");
        live.close().await.unwrap();

        let live = reopen().await;
        let mut events = clock.events(&live);
        clock.step("after");
        live.say("after", Delivery::Immediate).await.unwrap();
        result(&mut events, "after", Outcome::Blocked).await;
        assert_eq!(*tree.launches.lock().unwrap(), ["read"]);

        tree.uncertain.store(true, SeqCst);
        clock.step("uncertain");
        live.say("uncertain", Delivery::Immediate).await.unwrap();
        result(&mut events, "uncertain", Outcome::Blocked).await;
        tree.uncertain.store(false, SeqCst);
        tree.alive.store(false, SeqCst);
        clock.step("retry");
        live.say("retry", Delivery::Immediate).await.unwrap();
        result(&mut events, "retry", Outcome::Done).await;
        clock.step("stop after exit");
        assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
        clock.step("close after exit");
        live.close().await.unwrap();
        assert_eq!(*tree.launches.lock().unwrap(), ["read", "send"]);
    });
}

const CUT_TOOLS: &[&str] = &["send_slow", "read", "send"];
const WORDS: &str = "change the destination";

async fn crash_during_cut(clock: &Clock, path: &Path) -> (PathBuf, RunId, MessageId) {
    clock.step("open interrupted session");
    let (parts, counts) = scenario(path, &[&["send_slow"]], false);
    clock.watch(counts.clone());
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(CUT_TOOLS), How::Create, first)
        .await
        .unwrap();
    let mut events = clock.events(&live);
    clock.step("start send_slow");
    counts.first_started.notified().await;
    let run = loop {
        let event = events.recv().await;
        match event.kind {
            EventKind::Used(_) => {}
            EventKind::ToolStarted { call_id, .. } if call_id == "a_0" => break event.run,
            other => panic!("unexpected event before cut: {other:?}"),
        }
    };
    clock.step("interrupt send_slow");
    let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
    while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
    clock.step("close interrupted session");
    live.close().await.unwrap();
    assert_eq!(*counts.ledger.lock().unwrap(), ["send_slow"]);

    // Each physical line is one sync. Keep the arrival but no worker reply.
    let journal = fs::read_to_string(path).unwrap();
    let mut prefix = String::new();
    for batch in journal.split_inclusive('\n') {
        prefix.push_str(batch);
        if batch.contains(WORDS) {
            break;
        }
    }
    assert!(prefix.contains(WORDS));
    assert!(!prefix.contains(r#"\"event\":\"gone\""#));
    let crash = path.with_extension("cut");
    fs::write(&crash, prefix).unwrap();
    (crash, run, id)
}

struct CutRecovery {
    tree: Arc<Tree>,
    can_stop: bool,
    stopped: Arc<AtomicBool>,
    rechecked: AtomicBool,
    checks: AtomicUsize,
    requests: AtomicUsize,
}

struct SurvivorHandle {
    tree: Arc<Tree>,
    can_stop: bool,
    stopped: Arc<AtomicBool>,
}

impl Running for SurvivorHandle {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        panic!("recovery must stop the interrupted worker")
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async move {
            self.stopped.store(true, SeqCst);
            self.tree.alive.store(!self.can_stop, SeqCst);
            Stopped {
                gone: self.can_stop,
                text: "output from recovery".into(),
            }
        })
    }
}

impl Tools for CutRecovery {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_ne!(begun.call().tool, "send_slow");
        self.tree.launch(begun)
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async move {
            if self.stopped.load(SeqCst) {
                self.rechecked.store(true, SeqCst);
                if self.tree.alive.load(SeqCst) {
                    return Reopened::CannotTell;
                }
                return Reopened::Gone;
            }
            Reopened::Alive(Box::new(SurvivorHandle {
                tree: self.tree.clone(),
                can_stop: self.can_stop,
                stopped: self.stopped.clone(),
            }))
        })
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        self.tree.survivors(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        assert_eq!(gone.receipt().identity, IDENTITY);
        assert!(self.can_stop && self.rechecked.load(SeqCst));
        self.checks.fetch_add(1, SeqCst);
        Box::pin(async { Effect::Unknown })
    }
}

impl Model for CutRecovery {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        assert_eq!(self.checks.load(SeqCst), usize::from(self.can_stop));
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        let blocks = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap());
        assert_eq!(blocks.clone().filter(|b| b["text"] == WORDS).count(), 1);
        if self.requests.fetch_add(1, SeqCst) == 0 {
            assert!(blocks.clone().any(|b| {
                b["tool_use_id"] == "a_0"
                    && b["content"]
                        .as_str()
                        .unwrap()
                        .contains("output from recovery")
            }));
            assert_eq!(blocks.last().unwrap()["text"], WORDS);
            let answer = [Piece::Text("received".into()), Piece::End(Stop::Done)];
            return Box::pin(async move {
                Ok(Box::new(Pieces(answer.into_iter())) as Box<dyn Answering>)
            });
        }
        Conversation.send(wire, cancel)
    }
}

async fn recover_cut<'a>(
    clock: &'a Clock,
    path: &Path,
    can_stop: bool,
) -> (
    psys_runtime::Live,
    Stream<'a>,
    Arc<CutRecovery>,
    RunId,
    MessageId,
) {
    let (crash, run, id) = crash_during_cut(clock, path).await;
    let recovery = Arc::new(CutRecovery {
        tree: Arc::new(Tree {
            alive: AtomicBool::new(true),
            ..Tree::default()
        }),
        can_stop,
        stopped: Arc::default(),
        rechecked: AtomicBool::new(false),
        checks: AtomicUsize::new(0),
        requests: AtomicUsize::new(0),
    });
    clock.step("reopen interrupted worker");
    let (mut parts, _, counts) = fixture(&crash, Conversation, false);
    clock.watch(counts);
    parts.hands = Some(recovery.clone());
    parts.model = recovery.clone();
    let live = Icarus::new(parts)
        .open(key(), settings(CUT_TOOLS), How::Resume, None)
        .await
        .unwrap();
    clock.step("interrupted worker result");
    let mut events = clock.events(&live);
    assert_eq!(
        next_action(&mut events).await,
        EventKind::ToolEnded {
            call_id: "a_0".into(),
            how: Outcome::Unknown,
        }
    );
    assert!(recovery.rechecked.load(SeqCst));
    assert!(recovery.tree.launches.lock().unwrap().is_empty());
    (live, events, recovery, run, id)
}

async fn received(events: &mut Stream<'_>) -> RunId {
    events.clock.step("deliver immediate words");
    loop {
        let event = events.recv().await;
        match event.kind {
            EventKind::Used(_) | EventKind::Text(_) | EventKind::Placed { .. } => {}
            EventKind::Ended {
                answer: Some(s), ..
            } if s == "received" => return event.run,
            other => panic!("unexpected event after delivery: {other:?}"),
        }
    }
}

#[test]
fn stopping_a_survivor_on_reopen_delivers_immediate_words_in_the_same_run() {
    scene(async |clock| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (live, mut events, recovery, run, _) = recover_cut(clock, &path, true).await;
        assert_eq!(received(&mut events).await, run);
        clock.step("close confirmed recovery");
        live.close().await.unwrap();
        assert_eq!(recovery.checks.load(SeqCst), 1);
        assert_eq!(recovery.requests.load(SeqCst), 1);
        assert!(recovery.tree.launches.lock().unwrap().is_empty());
    });
}

#[test]
fn an_unconfirmed_cut_returns_immediate_words_and_guards_later_outward_calls() {
    scene(async |clock| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (live, mut events, recovery, run, id) = recover_cut(clock, &path, false).await;
        clock.step("return unread words");
        assert_eq!(
            next_action(&mut events).await,
            EventKind::Unread {
                id,
                delivery: Delivery::Immediate,
                placed: false,
            }
        );
        assert_eq!(
            next_action(&mut events).await,
            EventKind::Ended {
                why: "StillRunning".into(),
                answer: None,
            }
        );
        assert_eq!(recovery.requests.load(SeqCst), 0);
        let journal = fs::read_to_string(path.with_extension("cut")).unwrap();
        assert_eq!(journal.matches(WORDS).count(), 1);

        // The app resends the returned words. The old arrival stays unplaced.
        clock.step("resend returned words");
        assert_ne!(live.say(WORDS, Delivery::Immediate).await.unwrap(), id);
        assert_ne!(received(&mut events).await, run);
        assert_eq!(recovery.requests.load(SeqCst), 1);
        clock.step("read");
        live.say("read", Delivery::Immediate).await.unwrap();
        result(&mut events, "read", Outcome::Done).await;
        clock.step("before");
        live.say("before", Delivery::Immediate).await.unwrap();
        result(&mut events, "before", Outcome::Blocked).await;
        assert_eq!(*recovery.tree.launches.lock().unwrap(), ["read"]);

        recovery.tree.alive.store(false, SeqCst);
        clock.step("retry");
        live.say("retry", Delivery::Immediate).await.unwrap();
        result(&mut events, "retry", Outcome::Done).await;
        clock.step("close unconfirmed recovery");
        live.close().await.unwrap();
        assert_eq!(recovery.checks.load(SeqCst), 0);
        assert_eq!(*recovery.tree.launches.lock().unwrap(), ["read", "send"]);
    });
}

#[test]
fn unlisted_worker_blocks_only_outward_calls_until_reopened_as_gone() {
    scene(async |clock| {
        let dir = tempfile::tempdir().unwrap();
        let crash = crash_at_release(clock, &dir.path().join("chat")).await;
        let tree = Arc::new(Tree {
            uncertain: AtomicBool::new(true),
            ..Tree::default()
        });
        clock.step("reopen unlisted worker");
        let (mut parts, _, counts) = fixture(&crash, Conversation, false);
        clock.watch(counts);
        parts.hands = Some(tree.clone());
        let live = Icarus::new(parts)
            .open(key(), settings(TOOLS), How::Resume, None)
            .await
            .unwrap();
        let mut events = clock.events(&live);
        result(&mut events, "a_0", Outcome::Unknown).await;
        assert!(tree.probes.load(SeqCst) > 0);
        assert!(tree.launches.lock().unwrap().is_empty());

        clock.step("hello");
        live.say("hello", Delivery::Immediate).await.unwrap();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { answer: Some(answer), .. } if answer == "hello back"
        ));
        clock.step("read");
        live.say("read", Delivery::Immediate).await.unwrap();
        result(&mut events, "read", Outcome::Done).await;

        for id in ["uncertain", "again"] {
            let before = tree.probes.load(SeqCst);
            clock.step(id);
            live.say(id, Delivery::Immediate).await.unwrap();
            result(&mut events, id, Outcome::Blocked).await;
            assert!(tree.probes.load(SeqCst) > before);
            assert_eq!(*tree.launches.lock().unwrap(), ["read"]);
        }

        let before = tree.probes.load(SeqCst);
        tree.gone.store(true, SeqCst);
        clock.step("retry");
        live.say("retry", Delivery::Immediate).await.unwrap();
        result(&mut events, "retry", Outcome::Done).await;
        assert!(tree.probes.load(SeqCst) > before);
        clock.step("close unlisted worker");
        live.close().await.unwrap();
        assert_eq!(*tree.launches.lock().unwrap(), ["read", "send"]);
    });
}
