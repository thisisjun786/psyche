// SPDX-License-Identifier: AGPL-3.0-only
#[cfg(target_os = "linux")]
#[path = "child_actions/external.rs"]
mod external;
#[path = "child_actions/isolation.rs"]
mod isolation;
#[path = "child_actions/uncertain.rs"]
mod uncertain;
#[path = "child_actions/unconfirmed.rs"]
mod unconfirmed;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::host::dispatch::{Clock, Dispatcher};
use psys_runtime::{EventKind, How as Open, Icarus, Parts};
use psys_session_journal::{
    Begun, FileStore, Session,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

const CRASH: &str = "ICARUS_CHILD_ACTION_CRASH";
const OUTPUT: &str = "bridge clearance 17";
const RESULT: &str = "east route clear";

struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}

fn opening(dir: &Path, format: Format) -> Opening {
    let tool = |name: &str| Tool {
        name: name.into(),
        about: format!("{name} a route"),
        schema: Json(r#"{"type":"object"}"#.into()),
    };
    let tools = vec![psys_runtime::delegate_tool(), tool("read"), tool("write")];
    Opening {
        affinity: parent(),
        format,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("routes".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: tools.iter().map(|t| t.name.clone()).collect(),
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 5,
                all_deaths: 8,
                ms: 60000,
            },
        },
        tools,
    }
}

struct Hands(PathBuf);
impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            assert_ne!(begun.session(), &parent());
            assert_eq!(begun.call().tool, "read");
            fs::File::create_new(self.0.join("launch")).expect("duplicate launch");
            Ok(Box::new(Hands(self.0.clone())) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        panic!("completed worker reopened")
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("completed effect rechecked")
    }
}

impl Pending for Hands {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [3; 16],
        }
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, self.identity());
        Some(self)
    }
}

impl Running for Hands {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            let mut log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join("executions"))
                .unwrap();
            writeln!(log, "read").unwrap();
            log.sync_all().unwrap();
            ActResult::Completed(OUTPUT.into())
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("completed worker stopped")
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct Script(Format);
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.0, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let call = |id: &str, tool: &str, args: &str| {
                Piece::Block(Block::Call {
                    id: id.into(),
                    item_id: (self.0 == Format::Responses).then(|| format!("fc_{id}")),
                    tool: tool.into(),
                    args: Json(args.into()),
                })
            };
            let done = |text: &str| vec![Piece::Text(text.into()), Piece::End(Stop::Done)];
            let text = std::str::from_utf8(&wire.plain).unwrap();
            assert!(!text.contains("Updated survey instructions."));
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let results: Vec<_> = match self.0 {
                Format::Messages => body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|m| m["content"].as_array().unwrap())
                    .filter(|b| b["type"] == "tool_result")
                    .map(|b| b["tool_use_id"].as_str().unwrap())
                    .collect(),
                Format::Responses => body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|b| b["type"] == "function_call_output")
                    .map(|b| b["call_id"].as_str().unwrap())
                    .collect(),
            };
            let pieces = if text.contains("choose route") {
                if results.is_empty() {
                    vec![
                        call(
                            "survey",
                            "delegate",
                            r#"{"name":"east","task":"inspect bridge","tools":["read"]}"#,
                        ),
                        Piece::End(Stop::Calls),
                    ]
                } else {
                    assert_eq!(results, ["survey"]);
                    assert_eq!(text.matches(RESULT).count(), 1);
                    done("finished")
                }
            } else {
                assert!(text.contains("inspect bridge"));
                if results.is_empty() {
                    vec![call("inspect", "read", "{}"), Piece::End(Stop::Calls)]
                } else {
                    assert_eq!(text.matches(OUTPUT).count(), 1);
                    if results == ["inspect"] {
                        // Hold the first request containing the synced result. The
                        // test host kills this process before the child can reply.
                        if std::env::var_os(CRASH).is_some() {
                            println!("\nchild-ready");
                            return std::future::pending().await;
                        }
                        vec![
                            call("edit", "write", "{}"),
                            call("nested", "delegate", r#"{"name":"west","task":"check"}"#),
                            Piece::End(Stop::Calls),
                        ]
                    } else {
                        assert_eq!(results, ["inspect", "edit", "nested"]);
                        done(RESULT)
                    }
                }
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn drive(dir: &Path, format: Format, resume: bool) {
    let plugs = Dispatcher::new(Default::default()).unwrap();
    drive_with(dir, format, resume, plugs).await;
}

async fn drive_with(dir: &Path, format: Format, resume: bool, plugs: Dispatcher) {
    let root = dir.to_owned();
    let mut parts = Parts::new(
        Arc::new(Script(format)),
        Gate::new(Box::new(Allow)),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    // A text-only product update must not cancel or rewrite an interrupted job.
    parts.worker = Some(psys_runtime::Worker {
        fixed: if resume {
            "Updated survey instructions."
        } else {
            "Original survey instructions."
        }
        .into(),
        kit_tools: Some(vec!["read".into()]),
    });
    parts.plugs = plugs;
    parts.classify = |_| Kind::Read;
    parts.hands = Some(Arc::new(Hands(dir.into())));
    let root = dir.to_owned();
    parts.child_hands = Some(Arc::new(move |key, grant| {
        assert_ne!(key, &parent());
        assert_eq!(grant.tools, ["read"]);
        Ok(Arc::new(Hands(root.clone())))
    }));
    tokio::time::timeout(Duration::from_secs(10), async {
        let live = Icarus::new(parts)
            .open(
                parent(),
                opening(dir, format),
                Open::Either,
                (!resume).then(|| ("choose route".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events_after(0);
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Question { .. } => panic!("unexpected approval request"),
                EventKind::Failure(error) => panic!("{error}"),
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
    .expect("child action scene stalled");
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Allow)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

async fn verify(dir: &Path, finished: bool) -> SessionKey {
    assert_eq!(
        fs::read_to_string(dir.join("executions")).unwrap(),
        "read\n"
    );
    let log = journal(dir, parent()).await;
    let starts: Vec<_> = log
        .iter()
        .filter_map(|i| match &i.event {
            Entry::ChildStarted(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(starts.len(), 1);
    let start = starts[0];
    assert_eq!(start.call_id, "survey");
    assert_eq!(start.grant.tools, ["read"]);
    let settlements: Vec<_> = log
        .iter()
        .filter_map(|i| match &i.event {
            Entry::ChildSettled(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(settlements.len(), usize::from(finished));
    if finished {
        assert_eq!(settlements[0].call_id, start.call_id);
        assert_eq!(settlements[0].how, ChildHow::Done);
        assert_eq!(settlements[0].result, RESULT);
    }
    let child = journal(dir, start.child.clone()).await;
    assert!(matches!(&child[0].event, Entry::Opened(o)
        if o.parent == Some(start.first(&parent())) && o.grant == start.grant
            && o.fixed == "Original survey instructions."
            && o.tools.len() == 1 && o.tools[0].name == "read"));
    let mut outcomes = Vec::new();
    let mut answers = Vec::new();
    for item in &child {
        match &item.event {
            Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. } => {
                if id == "inspect" {
                    assert_eq!(text, OUTPUT);
                }
                outcomes.push((id.as_str(), *how));
            }
            Entry::ChildStarted(_) | Entry::ChildSettled(_) => panic!("grandchild created"),
            Entry::Ended { answer, .. } => answers.push(answer.as_deref()),
            _ => {}
        }
    }
    let mut expected = vec![("inspect", How::Done)];
    if finished {
        expected.extend([("edit", How::Blocked), ("nested", How::Blocked)]);
        assert_eq!(answers, [Some(RESULT)]);
    } else {
        assert!(answers.is_empty());
    }
    assert_eq!(outcomes, expected);
    start.child.clone()
}

async fn exercise(format: Format, name: &str) {
    if std::env::var_os(CRASH).is_some() {
        drive(&std::env::current_dir().unwrap(), format, false).await;
        panic!("missed child action gate");
    }
    let control = tempfile::tempdir().unwrap();
    drive(control.path(), format, false).await;
    verify(control.path(), true).await;

    let dir = tempfile::tempdir().unwrap();
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CRASH, "1")
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    if !lines.any(|line| line.unwrap() == "child-ready") {
        panic!(
            "gate missed, process exited with {}",
            process.wait().unwrap()
        );
    }
    process.kill().unwrap();
    assert!(!process.wait().unwrap().success());
    let child = verify(dir.path(), false).await;
    if format == Format::Messages {
        isolation::check_interrupted_worker(dir.path(), &child).await;
    }
    drive(dir.path(), format, true).await;
    assert_eq!(verify(dir.path(), true).await, child);
}

#[tokio::test]
async fn child_actions_messages() {
    exercise(Format::Messages, "child_actions_messages").await;
}

#[tokio::test]
async fn child_actions_responses() {
    exercise(Format::Responses, "child_actions_responses").await;
}

/// Every reading is an hour after the last, as in a fast simulation.
#[derive(Default)]
struct Racing(std::sync::atomic::AtomicU64);
impl Clock for Racing {
    fn now(&self) -> At {
        let hours = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        At(1_775_034_000_000 + hours * 3_600_000)
    }
    fn until(&self, _: At) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_racing_host_clock_never_uses_up_the_time_of_a_child() {
    let dir = tempfile::tempdir().unwrap();
    let plugs = Dispatcher::with_clock(Default::default(), Arc::<Racing>::default()).unwrap();
    drive_with(dir.path(), Format::Messages, false, plugs).await;
    let child = verify(dir.path(), true).await;
    // The child records by the clock of its parent.
    for key in [parent(), child] {
        for item in journal(dir.path(), key).await {
            assert_eq!(item.at.0 % 3_600_000, 0, "{item:?}");
        }
    }
}
