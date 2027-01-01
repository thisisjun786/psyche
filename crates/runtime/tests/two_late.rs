// SPDX-License-Identifier: AGPL-3.0-only
#[path = "two_late/disk.rs"]
mod disk;
#[path = "two_late/model.rs"]
mod model;
#[path = "common/session.rs"]
mod session;

use psys_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{Decision, EventKind, How as Open, Icarus, Parts, Reason, Status};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

const GOAL: &str = "inspect both bridges";
const ID: [&str; 2] = ["survey_east", "survey_west"];
const TASK: [&str; 2] = ["inspect east", "inspect west"];
const RESULT: [&str; 2] = ["east is clear", "west is closed"];
const UPDATE: &str = "report progress";
const ACK: &str = "progress noted";
const DONE: &str = "survey complete";

struct Ask;
impl Rules for Ask {
    fn may(&self, _: &SessionKey, _: &Call, yes: bool) -> Option<bool> {
        yes.then_some(true)
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}

fn opening(dir: &Path, format: Format) -> Opening {
    Opening {
        affinity: parent(),
        format,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 256,
        lane: Lane("routes".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: vec!["delegate".into()],
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 5,
                all_deaths: 8,
                ms: 60000,
            },
        },
        tools: vec![psys_runtime::delegate_tool()],
    }
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Ask)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

async fn run(dir: &Path, format: Format, order: [usize; 2], kill: Option<usize>) {
    let resume = dir.join("parent").exists();
    let history = if resume {
        journal(dir, parent()).await
    } else {
        vec![]
    };
    let mut updated = history
        .iter()
        .any(|i| matches!(&i.event, Entry::Words(m) if m.text == UPDATE));
    let reverse = order[0] == 1;
    let closed = |id| {
        history
            .iter()
            .any(|i| matches!(i.event, Entry::QuestionClosed { id: q, .. } if q == id))
    };
    let script = Arc::new(model::Script::new(dir, format, reverse));
    let disk = disk::Factory::new(script.clone(), kill);
    let parts = Parts::new(script.clone(), Gate::new(Box::new(Ask)), move |key| {
        disk.store(key)
    });
    let live = Icarus::new(parts)
        .open(
            parent(),
            opening(dir, format),
            Open::Either,
            (!resume).then_some((GOAL.into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events_after(0);
    let mut questions = [None; 2];
    let mut outputs = Vec::new();
    loop {
        match events.recv().await.expect("driver closed").kind {
            EventKind::Question {
                id,
                call_id,
                reason,
                ..
            } => {
                assert_eq!(reason, Reason::Permission);
                let index = ID.iter().position(|&s| s == call_id).unwrap();
                assert!(questions[index].replace(id).is_none());
                if let [Some(a), Some(b)] = questions {
                    // Wait for both questions before deciding either. On replay
                    // a prior decision may already have started its child.
                    for index in order {
                        let id = [a, b][index];
                        if closed(id) || (reverse && index == 0) {
                            continue;
                        }
                        assert_eq!(live.answer(id, Decision::Yes).await.unwrap(), Status::Taken);
                        script.entered[index].notified().await;
                    }
                }
            }
            EventKind::ToolOutput { call_id, text } => outputs.push((call_id, text)),
            EventKind::ToolEnded { call_id, how } => {
                assert_eq!(how, How::Done);
                if call_id == ID[1] {
                    if !updated {
                        updated = true;
                        live.say(UPDATE, Delivery::Immediate).await.unwrap();
                    }
                    // West settled while east was still asking. Only approve
                    // east after the parent accepted both provider slots.
                    let east = questions[0].unwrap();
                    if reverse && !closed(east) {
                        script.wait_for_ack().await;
                        assert_eq!(
                            live.answer(east, Decision::Yes).await.unwrap(),
                            Status::Taken
                        );
                    }
                }
            }
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Ended { why, answer } => {
                assert_eq!(answer.as_deref(), Some(DONE), "{why}");
                break;
            }
            _ => {}
        }
    }
    live.close().await.unwrap();
    assert_eq!(outputs, [1, 0].map(|i| (ID[i].into(), RESULT[i].into())));
    let items = journal(dir, parent()).await;
    let mut decisions = vec![];
    let mut starts = vec![];
    let mut slots = vec![];
    let mut answers = vec![];
    for item in &items {
        match &item.event {
            Entry::QuestionClosed { id, yes } => {
                assert!(*yes);
                decisions.push(*id);
            }
            Entry::ChildStarted(c) => starts.push(c),
            Entry::Pending { id } => slots.push((id.as_str(), PENDING_RESULT)),
            Entry::ChildSettled(c) => {
                assert_eq!(c.how, ChildHow::Done);
                slots.push((c.call_id.as_str(), c.result.as_str()));
            }
            Entry::Answer { answer, .. } => answers.push(answer.end.clone()),
            _ => {}
        }
    }
    assert_eq!(decisions, order.map(|i| questions[i].unwrap()));
    assert_eq!(
        answers,
        [Some(Stop::Calls), Some(Stop::Done), Some(Stop::Done)]
    );
    assert_eq!(
        slots,
        [
            (ID[0], PENDING_RESULT),
            (ID[1], RESULT[1]),
            (ID[0], RESULT[0])
        ]
    );
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].child, starts[1].child);
    check_end(&items, DONE);
    for i in 0..2 {
        let start = starts.iter().find(|s| s.call_id == ID[i]).unwrap();
        let child = journal(dir, start.child.clone()).await;
        let words: Vec<_> = child
            .iter()
            .filter_map(|item| match &item.event {
                Entry::Words(m) => Some(m.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(words, [TASK[i]]);
        check_end(&child, RESULT[i]);
    }
}

fn check_end(items: &[Item], expected: &str) {
    let ends: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Ended { answer, .. } => Some(answer.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [Some(expected)]);
}

macro_rules! case {
    ($name:ident, $format:ident, $order:expr) => {
        #[tokio::test]
        async fn $name() {
            disk::sweep(stringify!($name), Format::$format, $order).await;
        }
    };
}

case!(messages_east_first, Messages, [0, 1]);
case!(messages_west_first, Messages, [1, 0]);
case!(responses_east_first, Responses, [0, 1]);
case!(responses_west_first, Responses, [1, 0]);
