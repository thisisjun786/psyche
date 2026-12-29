// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_record::{Begun, tools::*};
use psyche_types::How as Outcome;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

#[path = "../common/paused.rs"]
mod paused;

async fn finish(parts: Parts, settings: Opening) {
    finish_with(parts, settings, How::Create).await;
}

async fn finish_with(parts: Parts, settings: Opening, how: How) {
    timeout(Duration::from_secs(5), async {
        let first = (how == How::Create).then(|| ("review".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(parent(), settings, how, first)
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
async fn unavailable_child_storage_stops_parent_without_inventing_a_result() {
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
    let live = Icarus::new(parts)
        .open(
            parent(),
            settings,
            How::Create,
            Some(("review".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    while let Some(event) = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
    {
        assert!(!matches!(
            event.kind,
            EventKind::Ended { .. } | EventKind::Text(_)
        ));
    }
    assert_eq!(
        live.health().cause(),
        Some(psyche_runtime::Module::Mnemosyne)
    );
    assert!(live.close().await.is_err());
    let log = items(dir.path(), parent()).await;
    assert!(
        log.iter()
            .any(|i| matches!(&i.event, Entry::ChildStarted(start) if start.call_id == "survey"))
    );
    assert!(
        !log.iter()
            .any(|i| matches!(i.event, Entry::ChildSettled(_)))
    );
    assert_eq!(model.0.lock().unwrap().len(), 1);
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
        if common::input(wire).ends_with("inspect") {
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
        FileStore::open(root.join(&key.name))
            .map(paused::PausedStore)
            .map_err(|e| StoreError::Unsure(e.to_string()))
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
            let child = common::input(wire).ends_with("inspect");
            let pieces = if body["messages"].as_array().unwrap().len() == 1 {
                let (id, tool, args) = if !child && self.0 == "named" {
                    (
                        "survey",
                        "delegate",
                        r#"{"name":"east","task":"inspect","tools":["read","remember"]}"#,
                    )
                } else if !child {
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

fn catalog(dir: &Path) -> Opening {
    let mut settings = opening(dir);
    for name in ["read", "remember", "correct"] {
        settings.grant.tools.push(name.into());
        settings.tools.push(Tool {
            name: name.into(),
            about: name.into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        });
    }
    settings
}

fn assembly(dir: &Path, request: &'static str, restricted: bool) -> Parts {
    let root = dir.to_owned();
    let mut parts = Parts::new(
        Arc::new(Attempt(request)),
        Gate::new(Box::new(Policy)),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    parts.child_hands = Some(Arc::new(|_, _| Ok(Arc::new(NoLaunch))));
    if restricted {
        parts.child_tools = |name| !matches!(name, "remember" | "correct");
    }
    parts
}

async fn check_catalog(dir: &Path, expected: &[&str]) -> SessionKey {
    let log = items(dir, parent()).await;
    let starts: Vec<_> = log
        .iter()
        .filter_map(|item| match &item.event {
            Entry::ChildStarted(start) => Some(start),
            _ => None,
        })
        .collect();
    assert_eq!(starts.len(), 1);
    let start = starts[0];
    assert_eq!(start.grant.tools, expected);
    let child = items(dir, start.child.clone()).await;
    let Entry::Opened(open) = &child[0].event else {
        panic!("missing child opening")
    };
    assert_eq!(open.grant, start.grant);
    let mut sorted = expected.to_vec();
    sorted.sort_unstable();
    assert_eq!(
        open.tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        sorted
    );
    start.child.clone()
}

#[tokio::test]
async fn omitted_tools_inherit_only_child_eligible_names() {
    let dir = tempfile::tempdir().unwrap();
    finish(assembly(dir.path(), "delegate", true), catalog(dir.path())).await;
    check_catalog(dir.path(), &["read"]).await;
}

#[tokio::test]
async fn named_excluded_tool_refuses_the_whole_delegation() {
    let dir = tempfile::tempdir().unwrap();
    finish(assembly(dir.path(), "named", true), catalog(dir.path())).await;
    let log = items(dir.path(), parent()).await;
    assert!(
        !log.iter()
            .any(|item| matches!(item.event, Entry::ChildStarted(_)))
    );
    assert!(log.iter().any(|item| matches!(&item.event,
        Entry::ToolResult { id, how: Outcome::Blocked, text, .. }
            if id == "survey" && text == "Not available now.")));
}

#[tokio::test]
async fn default_child_tools_keep_the_parent_catalog_except_delegate() {
    let dir = tempfile::tempdir().unwrap();
    finish(assembly(dir.path(), "delegate", false), catalog(dir.path())).await;
    check_catalog(dir.path(), &["read", "remember", "correct"]).await;
}

// Crash after the parent synced ChildStarted, before the child opened.
fn after_child_start(dir: &Path) -> tempfile::TempDir {
    let journal = fs::read_to_string(dir.join("parent")).unwrap();
    let start = journal.find(r#"\"kind\":\"child_started\""#).unwrap();
    let end = start + journal[start..].find('\n').unwrap();
    let copy = tempfile::tempdir().unwrap();
    fs::write(copy.path().join("parent"), &journal[..=end]).unwrap();
    copy
}

#[tokio::test]
async fn wider_filter_cannot_expand_a_recorded_child_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let settings = catalog(dir.path());
    finish(assembly(dir.path(), "delegate", true), settings.clone()).await;
    let key = check_catalog(dir.path(), &["read"]).await;
    let copy = after_child_start(dir.path());
    finish_with(
        assembly(copy.path(), "delegate", false),
        settings,
        How::Resume,
    )
    .await;
    assert_eq!(check_catalog(copy.path(), &["read"]).await, key);
}

#[tokio::test]
async fn tightening_the_tool_filter_on_resume_blocks_a_recorded_grant() {
    let dir = tempfile::tempdir().unwrap();
    let settings = catalog(dir.path());
    finish(assembly(dir.path(), "delegate", true), settings.clone()).await;
    let key = check_catalog(dir.path(), &["read"]).await;
    let copy = after_child_start(dir.path());
    let mut parts = assembly(copy.path(), "read", true);
    parts.child_tools = |_| false;
    finish_with(parts, settings, How::Resume).await;
    let child = items(copy.path(), key).await;
    assert!(child.iter().any(|i| matches!(&i.event,
        Entry::ToolResult { id, how: Outcome::Blocked, .. } if id == "attempt")));
}
