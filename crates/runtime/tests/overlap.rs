// SPDX-License-Identifier: AGPL-3.0-only
#[path = "overlap/disk.rs"]
mod disk;
#[path = "overlap/model.rs"]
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
use tokio::sync::Notify;

const GOAL: &str = "survey the routes";
const ID: [&str; 3] = ["east", "west", "north"];
const TASK: [&str; 3] = ["inspect east", "inspect west", "inspect north"];
const RESULT: [&str; 3] = ["east clear", "west closed", "north flooded"];
const UPDATE: &str = "report progress";
const ACK: &str = "waiting for permission";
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
        tools: vec![psys_runtime::delegate_tool()],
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
    Session::open(key, RunId(1), &Gate::new(Box::new(Ask)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

#[derive(Clone, Copy)]
struct Scene {
    format: Format,
    order: &'static [usize],
    words: bool,
}

impl Scene {
    fn placeholders(self) -> usize {
        self.order.len() - usize::from(!self.words)
    }

    async fn run(self, dir: &Path, kill: Option<usize>) {
        let history = if dir.join("parent").exists() {
            journal(dir, parent()).await
        } else {
            vec![]
        };
        // A child can have committed its answer but not yet ended or been
        // collected. Only children without an answer will enter send again.
        let mut answered = [false; 3];
        for item in &history {
            if let Entry::ChildStarted(start) = &item.event
                && dir.join(&start.child.name).exists()
            {
                let i = ID.iter().position(|&id| id == start.call_id).unwrap();
                answered[i] = journal(dir, start.child.clone())
                    .await
                    .iter()
                    .any(|item| matches!(item.event, Entry::Answer { .. }));
            }
        }
        let script = Arc::new(model::Script::new(dir, self));
        let disk = disk::Factory::new(script.clone(), kill);
        let parts = Parts::new(script.clone(), Gate::new(Box::new(Ask)), move |key| {
            disk.store(key)
        });
        let first = history
            .is_empty()
            .then_some((GOAL.into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(parent(), opening(dir, self.format), Open::Either, first)
            .await
            .unwrap();
        let mut events = live.events_after(0);
        let n = self.order.len();
        let mut questions = vec![];
        let mut outputs = vec![];
        let mut remaining = n;
        loop {
            match events.recv().await.expect("driver closed").kind {
                EventKind::Question {
                    id,
                    call_id,
                    reason,
                    ..
                } => {
                    assert_eq!(reason, Reason::Permission);
                    assert_eq!(call_id, ID[questions.len()]);
                    questions.push(id);
                    if questions.len() != n {
                        continue;
                    }
                    if self.words {
                        if !history
                            .iter()
                            .any(|item| matches!(&item.event, Entry::Words(m) if m.text == UPDATE))
                        {
                            live.say(UPDATE, Delivery::Immediate).await.unwrap();
                        }
                        if !dir.join("ack").exists() {
                            script.acknowledged.notified().await;
                        }
                    }
                    for &i in self.order {
                        let id = questions[i];
                        if !history.iter().any(|item| {
                            matches!(item.event, Entry::QuestionClosed { id: q, .. } if q == id)
                        }) {
                            assert_eq!(live.answer(id, Decision::Yes).await.unwrap(), Status::Taken);
                        }
                        if !answered[i] {
                            script.entered[i].notified().await;
                        }
                    }
                    // All outstanding sends are blocked. Replay ToolEnded
                    // from the beginning to advance the same gates on reopen.
                    script.release[n - 1].notify_one();
                }
                EventKind::ToolOutput { call_id, text } => outputs.push((call_id, text)),
                EventKind::ToolEnded { call_id, how } => {
                    assert_eq!(how, How::Done);
                    remaining -= 1;
                    assert_eq!(call_id, ID[remaining]);
                    if remaining > 0 {
                        script.release[remaining - 1].notify_one();
                    }
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Unread { .. } => panic!("undelivered words"),
                EventKind::Ended { why, answer } => {
                    assert_eq!(answer.as_deref(), Some(DONE), "{why}");
                    break;
                }
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert_eq!(remaining, 0);
        let expected: Vec<_> = (0..n)
            .rev()
            .map(|i| (ID[i].to_owned(), RESULT[i].to_owned()))
            .collect();
        assert_eq!(outputs, expected);
        self.verify(dir, &questions).await;
    }

    async fn verify(self, dir: &Path, questions: &[QuestionId]) {
        let items = journal(dir, parent()).await;
        let mut decisions = vec![];
        let mut starts = vec![];
        let mut pending = vec![];
        let mut settled = vec![];
        for item in &items {
            match &item.event {
                Entry::QuestionClosed { id, yes } => {
                    assert!(*yes);
                    decisions.push(*id);
                }
                Entry::ChildStarted(c) => {
                    assert!(settled.is_empty());
                    starts.push(c);
                }
                Entry::Pending { id } => pending.push(id.as_str()),
                Entry::ChildSettled(c) => {
                    assert_eq!(c.how, ChildHow::Done);
                    settled.push((c.call_id.as_str(), c.result.as_str()));
                }
                Entry::ToolResult { .. } | Entry::LateTool { .. } => panic!("extra result"),
                _ => {}
            }
        }
        let n = self.order.len();
        assert_eq!(questions.len(), n);
        assert_eq!(decisions.len(), n);
        assert_eq!(starts.len(), n);
        assert_eq!(pending, ID[..self.placeholders()]);
        assert_eq!(settled.len(), n);
        for (position, &i) in self.order.iter().enumerate() {
            assert_eq!(decisions[position], questions[i]);
            assert_eq!(starts[position].call_id, ID[i]);
            assert_eq!(settled[n - i - 1], (ID[i], RESULT[i]));
            let child = journal(dir, starts[position].child.clone()).await;
            check(&child, &[TASK[i]], &[Stop::Done], RESULT[i]);
        }
        if self.words {
            check(
                &items,
                &[GOAL, UPDATE],
                &[Stop::Calls, Stop::Done, Stop::Done],
                DONE,
            );
        } else {
            check(&items, &[GOAL], &[Stop::Calls, Stop::Done], DONE);
        }
    }
}

fn check(items: &[Item], words: &[&str], answers: &[Stop], end: &str) {
    let mut arrivals = vec![];
    let mut stops = vec![];
    let mut ends = vec![];
    for item in items {
        match &item.event {
            Entry::Words(m) => {
                assert_eq!(m.delivery, Delivery::Immediate);
                arrivals.push(m.text.as_str());
            }
            Entry::Answer { answer, .. } => stops.push(answer.end.clone().unwrap()),
            Entry::Ended { answer, .. } => ends.push(answer.as_deref()),
            _ => {}
        }
    }
    assert_eq!(arrivals, words);
    assert_eq!(stops, answers);
    assert_eq!(ends, [Some(end)]);
}

macro_rules! case {
    ($name:ident, $format:ident, $order:expr, $words:expr) => {
        #[tokio::test]
        async fn $name() {
            let scene = Scene {
                format: Format::$format,
                order: &$order,
                words: $words,
            };
            disk::sweep(stringify!($name), scene).await;
        }
    };
}

case!(messages_01, Messages, [0, 1], false);
case!(messages_10, Messages, [1, 0], false);
case!(responses_01, Responses, [0, 1], false);
case!(responses_10, Responses, [1, 0], false);
case!(messages_words_01, Messages, [0, 1], true);
case!(messages_words_10, Messages, [1, 0], true);
case!(responses_words_01, Responses, [0, 1], true);
case!(responses_words_10, Responses, [1, 0], true);
case!(messages_012, Messages, [0, 1, 2], false);
case!(messages_021, Messages, [0, 2, 1], false);
case!(messages_102, Messages, [1, 0, 2], false);
case!(messages_120, Messages, [1, 2, 0], false);
case!(messages_201, Messages, [2, 0, 1], false);
case!(messages_210, Messages, [2, 1, 0], false);
case!(responses_012, Responses, [0, 1, 2], false);
case!(responses_021, Responses, [0, 2, 1], false);
case!(responses_102, Responses, [1, 0, 2], false);
case!(responses_120, Responses, [1, 2, 0], false);
case!(responses_201, Responses, [2, 0, 1], false);
case!(responses_210, Responses, [2, 1, 0], false);
