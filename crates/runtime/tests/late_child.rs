// SPDX-License-Identifier: AGPL-3.0-only
#[path = "late_child/crashes.rs"]
mod crashes;
#[path = "late_child/mixed.rs"]
mod mixed;
#[path = "late_child/model.rs"]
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
    sync::Arc,
};

const GOAL: &str = "plan the crossing";
const WORDS: &str = "also check the clearance";
const CALL: &str = "survey";
const TASK: &str = "inspect the east bridge";
const ACK: &str = "waiting for approval";
const RESULT: &str = "east bridge clearance 17 metres";
const DENIED: &str = "Permission denied.";
const DONE: &str = "crossing report complete";

struct Policy {
    automatic: bool,
}

impl Rules for Policy {
    fn may(&self, who: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        assert_eq!(who, &parent());
        assert!(matches!(call.tool.as_str(), "delegate" | "write"));
        (self.automatic || said_yes).then_some(true)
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
        max_output: 128,
        lane: Lane("routes".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        tools: vec![psys_runtime::delegate_tool()],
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
    }
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(
        key,
        RunId(1),
        &Gate::new(Box::new(Policy { automatic: false })),
        file,
    )
    .await
    .unwrap()
    .items()
    .unwrap()
    .to_vec()
}

#[derive(Clone, Copy, Debug)]
struct Scene {
    format: Format,
    delivery: Delivery,
    decision: Decision,
    automatic: bool,
}

impl Scene {
    async fn drive(self, dir: &Path, kill: Option<usize>) {
        let history = if dir.join("parent").exists() {
            journal(dir, parent()).await
        } else {
            vec![]
        };
        let asked = history
            .iter()
            .any(|i| matches!(i.event, Entry::Question { .. }));
        let closed = history
            .iter()
            .any(|i| matches!(i.event, Entry::QuestionClosed { .. }));
        let sent = history
            .iter()
            .any(|i| matches!(&i.event, Entry::Words(m) if m.text == WORDS));
        // Boundary exercises the first words supplied to open on a continuing run.
        let first = if history.is_empty() {
            Some((GOAL.into(), Delivery::Immediate))
        } else if self.delivery == Delivery::Boundary
            && (asked || dir.join("before-answer").exists())
            && !sent
        {
            Some((WORDS.into(), Delivery::Immediate))
        } else {
            None
        };
        let disk = crashes::Disk::new(dir, kill);
        let ack = Arc::new(tokio::sync::Notify::new());
        let parts = Parts::new(
            Arc::new(model::Script(dir.into(), self, ack.clone())),
            Gate::new(Box::new(Policy {
                automatic: self.automatic,
            })),
            move |key| disk.store(key),
        );
        let live = Icarus::new(parts)
            .open(parent(), opening(dir, self.format), Open::Either, first)
            .await
            .unwrap();
        let mut events = live.events_after(0);
        let mut question = None;
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Question {
                    id,
                    call_id,
                    reason,
                    ..
                } => {
                    assert!(!self.automatic);
                    assert_eq!(reason, Reason::Permission);
                    assert_eq!(call_id, CALL);
                    assert!(question.replace(id).is_none());
                    if self.delivery == Delivery::Boundary {
                        if !asked {
                            // Leave the writer held, with no reply or second arrival.
                            std::process::exit(crashes::AT_GATE);
                        }
                    } else if !sent {
                        live.say(WORDS, self.delivery).await.unwrap();
                    }
                }
                // Used and Answer commit together. Replay this gate too when
                // the host died after the pending response but before answer().
                EventKind::Used(receipt) if receipt.request == 2 && self.automatic => {
                    ack.notify_one();
                }
                EventKind::Used(receipt) if receipt.request == 2 && !closed => {
                    let status = live.answer(question.unwrap(), self.decision).await.unwrap();
                    assert_eq!(status, Status::Taken);
                }
                EventKind::Ended { why, answer } => {
                    assert_eq!(answer.as_deref(), Some(DONE), "{why}");
                    break;
                }
                EventKind::Failure(error) => panic!("{error}"),
                EventKind::Unread { .. } => panic!("undelivered words"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        self.verify(dir).await;
    }

    async fn verify(self, dir: &Path) {
        let items = journal(dir, parent()).await;
        let yes = self.decision == Decision::Yes;
        let mut question = None;
        let mut child = None;
        let mut arrivals = vec![];
        let mut placed = vec![];
        let mut order = vec![];
        for item in &items {
            match &item.event {
                Entry::Words(m) => {
                    arrivals.push((m.text.as_str(), m.delivery, m.id));
                    order.push("words");
                }
                Entry::Placed(id) => placed.push(*id),
                Entry::Question { id, call_id, .. } => {
                    assert_eq!(call_id, CALL);
                    question = Some(*id);
                    order.push("ask");
                }
                Entry::Pending { id } => {
                    assert_eq!(id, CALL);
                    order.push("pending");
                }
                Entry::Answer { request, .. } => order.push(match request {
                    1 => "delegate",
                    2 => "ack",
                    3 => "final",
                    _ => panic!("extra parent answer"),
                }),
                Entry::QuestionClosed { id, yes: approved } => {
                    assert_eq!(Some(*id), question);
                    assert_eq!(*approved, yes);
                    order.push("decision");
                }
                Entry::ChildStarted(start) => {
                    assert_eq!(start.call_id, CALL);
                    child = Some(start.child.clone());
                    order.push("start");
                }
                Entry::ChildSettled(c) => {
                    assert_eq!(c.call_id, CALL);
                    assert_eq!(c.how, ChildHow::Done);
                    assert_eq!(c.result, RESULT);
                    order.push("settled");
                }
                Entry::LateTool { id, how, text, .. } => {
                    assert_eq!(id, CALL);
                    assert_eq!(*how, How::Blocked);
                    assert_eq!(text, DENIED);
                    order.push("denied");
                }
                Entry::ToolResult { .. } => panic!("second provider result"),
                Entry::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some(DONE));
                    order.push("end");
                }
                _ => {}
            }
        }
        let mut expected = if self.automatic {
            vec![
                "words", "words", "delegate", "start", "pending", "ack", "settled",
            ]
        } else {
            vec![
                "words", "delegate", "ask", "words", "pending", "ack", "decision",
            ]
        };
        if yes && !self.automatic {
            expected.extend(["start", "settled"]);
        } else if !yes {
            expected.push("denied");
        }
        expected.extend(["final", "end"]);
        assert_eq!(order, expected);
        assert_eq!(placed.len(), 2);
        assert_eq!(
            arrivals,
            [
                (GOAL, Delivery::Immediate, placed[0]),
                (WORDS, self.delivery, placed[1]),
            ]
        );
        if let Some(key) = child {
            let child = journal(dir, key).await;
            let events: Vec<_> = child
                .iter()
                .filter_map(|i| match &i.event {
                    Entry::Words(m) => Some(m.text.as_str()),
                    Entry::Ended { answer, .. } => Some(answer.as_deref().unwrap()),
                    _ => None,
                })
                .collect();
            assert_eq!(events, [TASK, RESULT]);
        }
    }
}

macro_rules! scene {
    ($name:ident, $format:ident, $delivery:ident, $decision:ident) => {
        scene!($name, $format, $delivery, $decision, false);
    };
    ($name:ident, $format:ident, $delivery:ident, $decision:ident, $automatic:expr) => {
        #[tokio::test]
        async fn $name() {
            let scene = Scene {
                format: Format::$format,
                delivery: Delivery::$delivery,
                decision: Decision::$decision,
                automatic: $automatic,
            };
            crashes::sweep(stringify!($name), async |dir, kill| {
                scene.drive(dir, kill).await
            })
            .await;
        }
    };
}

scene!(immediate_yes_messages, Messages, Immediate, Yes);
scene!(immediate_yes_responses, Responses, Immediate, Yes);
scene!(immediate_no_messages, Messages, Immediate, No);
scene!(immediate_no_responses, Responses, Immediate, No);
scene!(follow_yes_messages, Messages, FollowUp, Yes);
scene!(follow_yes_responses, Responses, FollowUp, Yes);
scene!(follow_no_messages, Messages, FollowUp, No);
scene!(follow_no_responses, Responses, FollowUp, No);
scene!(reopen_start_messages, Messages, Boundary, Yes);
scene!(reopen_start_responses, Responses, Boundary, Yes);
scene!(allow_all_messages, Messages, Boundary, Yes, true);
scene!(allow_all_responses, Responses, Boundary, Yes, true);
