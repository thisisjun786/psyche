// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Plug, PlugError, Plugs, Stopped as StoppedOutlet, StoppedIn};
use psys_runtime::{Error, Stopped as Report, host::dispatch::Dispatcher};
use psys_session_journal::Sessions;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::sync::Notify;

#[derive(Default)]
struct State {
    write_route: AtomicBool,
    started: Notify,
    launches: AtomicUsize,
    gone: AtomicBool,
    confirmed: AtomicBool,
    interrupt: Notify,
    updates: AtomicUsize,
    expire: Notify,
    requests: std::sync::Mutex<Vec<String>>,
    checks: AtomicUsize,
    model_calls: AtomicUsize,
    child_opens: AtomicUsize,
    /// What the parent's plug heard after each stop.
    stops: std::sync::Mutex<Vec<bool>>,
}

impl Plug<StoppedOutlet> for Worker {
    fn name(&self) -> &str {
        "stops"
    }
    fn at<'a>(&'a self, input: &'a StoppedIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
        if input.session == parent().name {
            self.0.stops.lock().unwrap().push(input.confirmed);
        }
        Box::pin(async { Ok(()) })
    }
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
        self.0.checks.fetch_add(1, SeqCst);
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
        self.1.model_calls.fetch_add(1, SeqCst);
        let text = String::from_utf8_lossy(&wire.plain);
        let update = text.contains("change course");
        let body = String::from_utf8_lossy(&wire.bytes);
        let includes_result =
            body.contains("\"tool_result\"") || body.contains("\"function_call_output\"");
        if !update && !includes_result {
            return self.0.send(wire, cancel);
        }
        self.1.requests.lock().unwrap().push(body.into_owned());
        Box::pin(async move {
            if update && self.1.write_route.swap(false, SeqCst) {
                let call = Piece::Block(Block::Call {
                    id: "route".into(),
                    item_id: (self.0.0 == Format::Responses).then(|| "fc_route".into()),
                    tool: "write".into(),
                    args: Json("{}".into()),
                });
                return Ok(
                    Box::new(Reply(vec![call, Piece::End(Stop::Calls)].into_iter()))
                        as Box<dyn Answering>,
                );
            }
            if update {
                self.1.updates.fetch_add(1, SeqCst);
                self.1.interrupt.notify_one();
            }
            Ok(Box::new(Reply(
                vec![Piece::Text("waiting".into()), Piece::End(Stop::Done)].into_iter(),
            )) as Box<dyn Answering>)
        })
    }
}

fn application(dir: &Path, format: Format, state: &Arc<State>) -> Icarus {
    Icarus::new(parts(dir, format, state))
}

fn parts(dir: &Path, format: Format, state: &Arc<State>) -> Parts {
    let store = Sessions::at(dir);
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
    parts.plugs = Dispatcher::new(Plugs {
        stopped: vec![Box::new(Worker(state.clone()))],
        ..Plugs::default()
    })
    .unwrap();
    parts.hands = Some(adapter.clone());
    parts.child_hands = Some(Arc::new(move |_, _| {
        adapter.0.child_opens.fetch_add(1, SeqCst);
        Ok(adapter.clone())
    }));
    parts
}

#[path = "deferred.rs"]
mod deferred;
#[path = "renew.rs"]
mod renew;

async fn scene(format: Format, interrupt: bool, reopen: bool, expire: bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let state = Arc::new(State::default());
    let app = application(dir.path(), format, &state);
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
                .any(|i| matches!(i.event, Entry::Loop(psys_loop::Event::Stop)))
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
    // No end is recorded, so `run.ended` stays silent. That the stop is not certain is told once.
    assert_eq!(*state.stops.lock().unwrap(), [false]);
    if reopen {
        live.close().await.unwrap();
        let items = db.entries(&parent()).unwrap().items;
        assert!(
            !items
                .iter()
                .any(|i| matches!(i.event, Entry::ChildSettled(_) | Entry::Ended { .. }))
        );
    }
    state.gone.store(true, SeqCst);
    if reopen {
        live = open(Open::Resume, None).await.unwrap();
    }
    assert!(state.confirmed.load(SeqCst) || !reopen);
    assert_eq!(live.stop().await.unwrap(), Report::Stopped);
    let stops = std::mem::take(&mut *state.stops.lock().unwrap());
    assert_eq!(stops, [false, true]);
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Exit {
    Stop,
    Close,
    Kill,
    RetrySay,
}

const KILL: &str = "PSYCHE_UNCONFIRMED_CHILD_DIR";

async fn start(app: &Icarus, state: &State, settings: Opening) -> psys_runtime::Live {
    let live = app
        .open(
            parent(),
            settings,
            Open::Create,
            Some(("choose route".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    state.started.notified().await;
    live
}

fn warning(text: &str) {
    assert_eq!(text.matches("outcome is unknown").count(), 1, "{text}");
    assert_eq!(
        text.matches("command may still be running").count(),
        1,
        "{text}"
    );
}

async fn worker_process(format: Format) {
    if let Some(path) = std::env::var_os(KILL) {
        let path = Path::new(&path);
        let state = Arc::new(State::default());
        let app = application(path, format, &state);
        let _live = start(&app, &state, opening(path, format)).await;
        println!("\nworker-released");
        std::future::pending::<()>().await;
    }
}

fn kill_worker(dir: &Path, name: &str) {
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(KILL, dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        BufReader::new(process.stdout.take().unwrap())
            .lines()
            .any(|line| line.unwrap() == "worker-released")
    );
    process.kill().unwrap();
    assert!(!process.wait().unwrap().success());
}

async fn reopen_words(format: Format, exit: Exit, name: &str) {
    worker_process(format).await;
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(State::default());
    let app = application(dir.path(), format, &state);
    let settings = opening(dir.path(), format);
    let previous = if exit == Exit::Kill {
        kill_worker(dir.path(), name);
        None
    } else {
        let live = start(&app, &state, settings.clone()).await;
        if exit == Exit::Close {
            assert!(
                matches!(live.close().await, Err(Error::Failure(ref e)) if e == "worker termination unconfirmed")
            );
            None
        } else {
            assert!(matches!(live.stop().await, Ok(Report::StillRunning(_))));
            if exit == Exit::RetrySay {
                assert_eq!(
                    live.say("too soon", Delivery::Immediate).await,
                    Err(Error::Busy)
                );
                state.gone.store(true, SeqCst);
                Some(live)
            } else {
                live.close().await.unwrap();
                None
            }
        }
    };
    let checks = state.checks.load(SeqCst);
    let live = match previous {
        Some(live) => live,
        None => app
            .open(parent(), settings.clone(), Open::Resume, None)
            .await
            .unwrap(),
    };
    live.say("change course", Delivery::Immediate)
        .await
        .unwrap();
    state.interrupt.notified().await;
    let mut events = live.events();
    let mut ends = Vec::new();
    let mut outputs = 0;
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::ToolOutput { call_id, text } if call_id == "survey" => {
                outputs += 1;
                if exit != Exit::RetrySay {
                    warning(&text);
                }
            }
            EventKind::Ended { why, answer } => {
                ends.push(why);
                if let Some(text) = answer {
                    assert_eq!(text, "waiting");
                    break;
                }
            }
            EventKind::Failure(e) => panic!("{e}"),
            _ => {}
        }
    }
    assert_eq!(outputs, 1);
    match exit {
        Exit::Stop => assert_eq!(ends, ["StillRunning", "Answer"]),
        Exit::RetrySay => assert_eq!(ends, ["Stopped", "Answer"]),
        _ => assert_eq!(ends, ["Answer"]),
    }
    assert!(state.checks.load(SeqCst) > checks);
    assert_eq!(state.confirmed.load(SeqCst), exit == Exit::RetrySay);
    if exit != Exit::RetrySay {
        let requests = state.requests.lock().unwrap();
        warning(&requests[0]);
        warning(requests.last().unwrap());
    }
    live.close().await.unwrap();
    app.open(parent(), settings, Open::Resume, None)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let db = Sessions::at(dir.path());
    let items = db.entries(&parent()).unwrap().items;
    let mut deliveries = vec![];
    for item in items {
        match item.event {
            Entry::ChildStarted(s) => {
                assert_eq!(db.entries(&s.child).unwrap().launches.len(), 1);
                deliveries.push("started");
            }
            Entry::ChildSettled(s) => {
                assert_eq!(s.how, ChildHow::Unknown);
                if exit != Exit::RetrySay {
                    warning(&s.result);
                }
                deliveries.push("unknown");
            }
            Entry::ToolResult { .. } | Entry::LateTool { .. } => panic!("duplicate result"),
            _ => {}
        }
    }
    assert_eq!(deliveries, ["started", "unknown"]);
    assert_eq!(state.launches.load(SeqCst), usize::from(exit != Exit::Kill));
}

macro_rules! words_case {
    ($name:ident, $format:ident, $exit:ident) => {
        #[tokio::test]
        async fn $name() {
            tokio::time::timeout(
                Duration::from_secs(5),
                reopen_words(
                    Format::$format,
                    Exit::$exit,
                    concat!("unconfirmed::", stringify!($name)),
                ),
            )
            .await
            .unwrap();
        }
    };
}
words_case!(messages_after_stop, Messages, Stop);
words_case!(responses_after_stop, Responses, Stop);
words_case!(messages_without_stop, Messages, Close);
words_case!(responses_without_stop, Responses, Close);
words_case!(messages_killed, Messages, Kill);
words_case!(responses_killed, Responses, Kill);
words_case!(messages_retry_say, Messages, RetrySay);
words_case!(responses_retry_say, Responses, RetrySay);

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
