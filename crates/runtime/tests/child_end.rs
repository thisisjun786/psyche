// SPDX-License-Identifier: AGPL-3.0-only
use psys_loop::Event;
use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{How, Icarus, Parts};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::{path::Path, sync::Arc};

struct Offline;

impl Rules for Offline {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        panic!("recovery retried a call")
    }
}

impl Model for Offline {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        panic!("recovery prepared another request")
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        panic!("recovery contacted the model")
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "cartographer").unwrap(),
        name: name.into(),
    }
}

fn opening() -> Opening {
    Opening {
        affinity: key("survey"),
        format: Format::Messages,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("maps".into()),
        fixed: "Compare routes.".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: "survey".into(),
            about: "Check a route.".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        }],
        shape: None,
        grant: ChildGrant {
            folder: "/maps".into(),
            tools: vec!["survey".into()],
            limits: Limits {
                turns: 6,
                retries: 1,
                deaths: 0,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    }
}

async fn journal(path: &Path) -> Session<FileStore> {
    Session::open(
        key("survey"),
        RunId(7),
        &Gate::new(Box::new(Offline)),
        FileStore::open(path).unwrap(),
    )
    .await
    .unwrap()
}

fn settlement(id: &str, how: ChildHow, result: &str) -> Entry {
    Entry::ChildSettled(ChildSettled {
        call_id: id.into(),
        how,
        result: result.into(),
    })
}

async fn seed(path: &Path, wake: bool) -> Session<FileStore> {
    let mut session = journal(path).await;
    let opening = opening();
    let routes = ["east", "west", "north"];
    let answer = Answer {
        blocks: routes
            .iter()
            .map(|id| Block::Call {
                item_id: None,
                id: (*id).into(),
                tool: "survey".into(),
                args: Json("{}".into()),
            })
            .collect(),
        end: Some(Stop::Calls),
        native_stop: None,
    };
    let mut entries = vec![
        Entry::Opened(Box::new(opening.clone())),
        Entry::Loop(Event::Go),
        Entry::Loop(Event::Ready { attempt: 1 }),
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer,
        },
        Entry::Loop(Event::Called {
            attempt: 1,
            kinds: vec![Kind::Child; routes.len()],
        }),
    ];
    for (id, route) in routes.into_iter().enumerate() {
        entries.push(Entry::Loop(Event::Allowed {
            id: id as u64,
            rev: 0,
        }));
        entries.push(Entry::ChildStarted(ChildStarted {
            call_id: route.into(),
            child: key(route),
            grant: opening.grant.clone(),
            carry: None,
            route: None,
            brief: None,
        }));
    }
    entries.extend([
        settlement("east", ChildHow::Done, "bridge open"),
        Entry::Loop(Event::ChildDone { id: 0 }),
        Entry::Pending { id: "west".into() },
        Entry::Pending { id: "north".into() },
    ]);
    if wake {
        // Wake the parked parent. A crash while preparing counts against deaths.
        entries.push(Entry::Words(Message {
            id: MessageId(18),
            delivery: Delivery::Immediate,
            text: "Any news?".into(),
            files: vec![],
            speaker: None,
        }));
    }
    session.record_batch(entries).await.unwrap();
    session
}

async fn reopen(path: &Path) -> psys_runtime::Live {
    let file = path.to_owned();
    let app = Icarus::new(Parts::new(
        Arc::new(Offline),
        Gate::new(Box::new(Offline)),
        move |_| FileStore::open(&file).map_err(|e| StoreError::Unsure(e.to_string())),
    ));
    app.open(key("survey"), opening(), How::Resume, None)
        .await
        .unwrap()
}

async fn resume(path: &Path) -> Vec<Item> {
    let live = reopen(path).await;
    live.close().await.unwrap();
    let items = journal(path).await.items().unwrap().to_vec();
    assert!(items.iter().all(|i| i.run == RunId(7)));
    assert_eq!(
        items
            .iter()
            .filter(|i| matches!(i.event, Entry::Ended { .. }))
            .count(),
        1
    );
    assert_eq!(
        items.last().unwrap().event,
        Entry::Ended {
            why: "KeepsDying".into(),
            answer: None,
        }
    );
    items
}

#[tokio::test]
async fn keeps_dying_commits_unknown_children_with_the_parent_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("survey");
    drop(seed(&path, true).await);
    let items = resume(&path).await;
    let outcomes: Vec<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::ChildSettled(c) => Some((c.call_id.as_str(), c.how)),
            Entry::ToolResult { .. } | Entry::LateTool { .. } => panic!("duplicate child result"),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            ("east", ChildHow::Done),
            ("west", ChildHow::Unknown),
            ("north", ChildHow::Unknown),
        ]
    );
    assert!(
        items
            .iter()
            .any(|i| i.event == settlement("east", ChildHow::Done, "bridge open"))
    );

    // FileStore commits one physical line per batch.
    let text = std::fs::read_to_string(path).unwrap();
    let batch: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    let end = items.last().unwrap().seq;
    assert_eq!(batch["seq"], end - 2);
    assert_eq!(batch["lines"].as_array().unwrap().len(), 3);
    assert!(
        items[items.len() - 3..items.len() - 1]
            .iter()
            .all(|i| matches!(i.event, Entry::ChildSettled(_)))
    );
}

async fn exit_before_end(path: &Path) -> ! {
    let mut session = seed(path, true).await;
    session.record(Entry::Loop(Event::PowerOn)).await.unwrap();
    session
        .record(Entry::Loop(Event::Gone { cut: 1, sure: true }))
        .await
        .unwrap();
    // Seed a split write directly. The current driver commits the end atomically.
    session
        .record_batch(vec![
            settlement("west", ChildHow::Unknown, "no signal"),
            settlement("north", ChildHow::Unknown, "no report"),
        ])
        .await
        .unwrap();
    // Exit with the writer still held. No close or destructor can run.
    std::process::exit(86)
}

#[tokio::test]
async fn stop_after_reopening_parked_children() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("parked");
    drop(seed(&path, false).await);
    let live = reopen(&path).await;
    assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
    live.close().await.unwrap();
    let items = journal(&path).await.items().unwrap().to_vec();
    let mut open = std::collections::HashSet::new();
    let mut settled = 0;
    for item in &items {
        match &item.event {
            Entry::ChildStarted(c) => assert!(open.insert(&c.call_id)),
            Entry::ChildSettled(c) => {
                assert!(open.remove(&c.call_id));
                settled += 1;
            }
            Entry::Ended { why, .. } => {
                assert_eq!(why, "Stopped");
                assert!(open.is_empty());
            }
            _ => {}
        }
    }
    assert_eq!(settled, 3);
    assert!(matches!(items.last().unwrap().event, Entry::Ended { .. }));
}

#[tokio::test]
async fn reopening_after_settlements_only_appends_the_missing_end() {
    const CHILD: &str = "PSYCHE_CHILD_END_JOURNAL";
    if let Some(path) = std::env::var_os(CHILD) {
        exit_before_end(Path::new(&path)).await;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("survey");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "reopening_after_settlements_only_appends_the_missing_end",
        ])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
    let prefix = journal(&path).await.items().unwrap().to_vec();
    assert_eq!(
        prefix.last().unwrap().event,
        settlement("north", ChildHow::Unknown, "no report")
    );

    let items = resume(&path).await;
    assert_eq!(items.len(), prefix.len() + 1);
    assert_eq!(&items[..prefix.len()], prefix.as_slice());
    assert_eq!(items.last().unwrap().seq, prefix.last().unwrap().seq + 1);
}
