// SPDX-License-Identifier: MIT
//! Inspect the requests that reach the model, the questions a person sees,
//! the child's durable journal and the actual release of the tool.
use super::*;
use psyche_outlets::outlets::{
    ActBefore, ActIn, Cx, Instructing, Narrow, OpeningIn, Outlet, Plug, PlugError, Plugs,
};
use psyche_runtime::{Decision, Status, host::dispatch::Dispatcher};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
};

const TASK: &str = r#"{"name":"east","task":"inspect bridge","tools":["read"]}"#;
const MEMORY: &str = "private memory of a \"winter\" visit";

struct Context(&'static str, &'static str);
impl<O: Outlet<Out = Vec<Note>>> Plug<O> for Context {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            Ok(vec![Note {
                text: self.1.into(),
                from: vec![],
                seen: Seen::ModelOnly,
            }])
        })
    }
}

struct IdentityPlug;
impl Plug<Instructing> for IdentityPlug {
    fn name(&self) -> &str {
        "persona"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async {
            Ok(Instructions {
                fixed: "private peer card".into(),
                session: "private mood".into(),
            })
        })
    }
}

struct Ask;
impl Plug<ActBefore> for Ask {
    fn name(&self) -> &str {
        "ask"
    }
    fn at<'a>(&'a self, input: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        Box::pin(async {
            Ok(if input.tool == "read" {
                Narrow::NoObjection
            } else {
                Narrow::Ask("private reason".into())
            })
        })
    }
}

struct Survey {
    requests: Mutex<Vec<Request>>,
    tool: &'static str,
    args: String,
}
impl Model for Survey {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.requests.lock().unwrap().push(request.clone());
        psyche_model::wire::wire(request, Format::Messages, "stable")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = String::from_utf8_lossy(&wire.bytes);
            let pieces = if text.contains("\"tool_result\"") {
                vec![Piece::Text("finished".into()), Piece::End(Stop::Done)]
            } else {
                let (tool, args) = if text.contains("choose route") {
                    (self.tool, self.args.as_str())
                } else {
                    ("read", "{}")
                };
                vec![
                    Piece::Block(Block::Call {
                        id: "call".into(),
                        item_id: None,
                        tool: tool.into(),
                        args: Json(args.into()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Policy(Arc<AtomicBool>);
impl Rules for Policy {
    fn may(&self, key: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(key != &parent() || call.tool != "read" || self.0.load(SeqCst))
    }
}

// The worker exists but is still behind the record's closed gate.
struct Prepare(PathBuf, Arc<AtomicBool>);
impl Tools for Prepare {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async {
            fs::write(self.0.join("prepared"), "").unwrap();
            self.1.store(false, SeqCst);
            Ok(Box::new(Hands(self.0.clone())) as Box<dyn Pending>)
        })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        panic!("unexpected reopen")
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("unexpected check")
    }
}

async fn survey(
    dir: &Path,
    tool: &'static str,
    args: &str,
    allowed: bool,
    revoke: bool,
) -> (Vec<Request>, Vec<EventKind>, Vec<Item>) {
    let model = Arc::new(Survey {
        requests: Mutex::default(),
        tool,
        args: args.into(),
    });
    let permit = Arc::new(AtomicBool::new(allowed));
    let root = dir.to_owned();
    let mut parts = Parts::new(
        model.clone(),
        Gate::new(Box::new(Policy(permit.clone()))),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    parts.classify = |name| {
        if name == "read" {
            Kind::Read
        } else {
            Kind::Outward
        }
    };
    parts.hands = Some(Arc::new(Hands(dir.into())));
    let root = dir.to_owned();
    parts.child_hands = Some(Arc::new(move |_, _| {
        if revoke {
            Ok(Arc::new(Prepare(root.clone(), permit.clone())))
        } else {
            Ok(Arc::new(Hands(root.clone())))
        }
    }));
    parts.plugs = Dispatcher::new(Plugs {
        instructing: vec![Box::new(IdentityPlug)],
        opening: vec![Box::new(Context("memory", MEMORY))],
        heard: vec![Box::new(Context("feeling", "private feeling"))],
        acts_after: vec![Box::new(Context("world", "private world"))],
        act_before: vec![Box::new(Ask)],
        ..Plugs::default()
    })
    .unwrap();
    let mut settings = opening(dir, Format::Messages);
    settings.tail = "private session".into();
    let live = Icarus::new(parts)
        .open(
            parent(),
            settings,
            Open::Create,
            Some(("choose route".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    let mut questions = vec![];
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.unwrap().kind {
                q @ EventKind::Question { id, .. } => {
                    questions.push(q);
                    let decision = if args == TASK {
                        Decision::Yes
                    } else {
                        Decision::No
                    };
                    assert_eq!(live.answer(id, decision).await.unwrap(), Status::Taken);
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("finished"));
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    live.close().await.unwrap();
    let log = journal(dir, parent()).await;
    (
        std::mem::take(&mut *model.requests.lock().unwrap()),
        questions,
        log,
    )
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let store = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Allow)), store)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

async fn child(dir: &Path, log: &[Item]) -> Vec<Item> {
    let key = log
        .iter()
        .find_map(|i| match &i.event {
            Entry::ChildStarted(start) => Some(start.child.clone()),
            _ => None,
        })
        .unwrap();
    journal(dir, key).await
}

#[tokio::test]
async fn only_the_exact_task_reaches_the_question_and_child() {
    let d = tempfile::tempdir().unwrap();
    let (requests, questions, log) = survey(d.path(), "delegate", TASK, true, false).await;
    assert!(
        matches!(questions.as_slice(), [EventKind::Question { call, .. }] if call.tool == "delegate" && call.args == TASK)
    );
    assert!(!format!("{questions:?}").contains("private"));
    assert_eq!(requests.len(), 4);
    for marker in [
        "private peer card",
        "private mood",
        "private feeling",
        "private memory",
        "private session",
        "private world",
    ] {
        assert!(format!("{:?}", requests[3]).contains(marker), "{marker}");
    }
    assert!(d.path().join("executions").exists());
    for request in &requests[1..3] {
        let text = format!("{request:?}");
        assert!(text.contains("inspect bridge"));
        assert!(!text.contains("private"), "{text}");
    }
    assert!(!format!("{:?}", child(d.path(), &log).await).contains("private"));
}

#[tokio::test]
async fn a_private_note_copied_into_arguments_never_becomes_a_question_or_task() {
    for tool in ["delegate", "write"] {
        let d = tempfile::tempdir().unwrap();
        let args = if tool == "delegate" {
            serde_json::json!({"task":format!("inspect {MEMORY}"), "name":"east"})
        } else {
            serde_json::json!({"data":[{"body":MEMORY}]})
        };
        let (_, questions, log) = survey(d.path(), tool, &args.to_string(), true, false).await;
        assert!(questions.is_empty());
        assert!(
            !log.iter()
                .any(|i| matches!(i.event, Entry::Question { .. } | Entry::ChildStarted(_)))
        );
        assert!(log.iter().any(|i| matches!(
            i.event,
            Entry::ToolResult {
                how: How::Blocked,
                ..
            }
        )));
    }
}

#[tokio::test]
async fn child_cannot_use_a_read_the_parent_cannot_make() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, log) = survey(d.path(), "delegate", TASK, false, false).await;
    assert!(!d.path().join("launch").exists());
    assert!(child(d.path(), &log).await.iter().any(|i| matches!(
        i.event,
        Entry::ToolResult {
            how: How::Blocked,
            ..
        }
    )));
}

#[tokio::test]
async fn revocation_during_worker_preparation_prevents_release() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, log) = survey(d.path(), "delegate", TASK, true, true).await;
    assert!(d.path().join("prepared").exists());
    assert!(!d.path().join("executions").exists());
    assert!(child(d.path(), &log).await.iter().any(|i| matches!(
        i.event,
        Entry::ToolResult {
            how: How::Blocked,
            ..
        }
    )));
}
