// SPDX-License-Identifier: AGPL-3.0-only
mod common;
#[path = "common/session.rs"]
mod session;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{EventKind, How, Icarus, Parts, delegate_tool};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

const RESULT: &str = "The east bridge is open.";
const SUMMARY: &str = "Check the route east.";

struct AllowChild;
impl Rules for AllowChild {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        assert_eq!(call.act.kind, Kind::Child);
        Some(true)
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct SendPoint {
    first: String,
    messages: Vec<Value>,
    reply: oneshot::Sender<Vec<Piece>>,
}

impl SendPoint {
    fn answer(self, text: &str) {
        self.reply
            .send(vec![Piece::Text(text.into()), Piece::End(Stop::Done)])
            .unwrap();
    }

    fn exchange(&self, format: Format, expected: &str) {
        let call = &self.messages[1];
        let expected =
            format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\n{expected}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>");
        let result = &self.messages[2];
        match format {
            Format::Messages => {
                assert_eq!(call["role"], "assistant");
                assert_eq!(result["role"], "user");
                assert_eq!(call["content"].as_array().unwrap().len(), 1);
                assert_eq!(result["content"].as_array().unwrap().len(), 1);
                let call = &call["content"][0];
                let result = &result["content"][0];
                assert_eq!(call["type"], "tool_use");
                assert_eq!(call["name"], "delegate");
                assert_eq!(call["id"], "survey");
                assert_eq!(result["type"], "tool_result");
                assert_eq!(result["tool_use_id"], "survey");
                assert_eq!(
                    session::without_session(result["content"].as_str().unwrap()),
                    expected
                );
                assert_eq!(result["is_error"], false);
            }
            Format::Responses => {
                assert_eq!(call["type"], "function_call");
                assert_eq!(call["name"], "delegate");
                assert_eq!(call["call_id"], "survey");
                assert_eq!(result["type"], "function_call_output");
                assert_eq!(result["call_id"], "survey");
                assert_eq!(
                    session::without_session(result["output"].as_str().unwrap()),
                    expected
                );
            }
        }
    }
}

struct Script(Format, mpsc::UnboundedSender<SendPoint>);
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        match self.0 {
            Format::Messages => common::render(request),
            Format::Responses => psys_outlets::wire::wire(request, self.0, "runtime-tests"),
        }
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut body: Value = serde_json::from_slice(&wire.bytes).unwrap();
            let (field, first) = match self.0 {
                Format::Messages => ("messages", common::input(wire)),
                Format::Responses => {
                    let message = &body["input"][0];
                    assert_eq!(message["role"], "user");
                    assert_eq!(message["content"][0]["type"], "input_text");
                    (
                        "input",
                        message["content"][0]["text"].as_str().unwrap().to_owned(),
                    )
                }
            };
            let messages = serde_json::from_value(body[field].take()).unwrap();
            let (reply, wait) = oneshot::channel();
            self.1
                .send(SendPoint {
                    first,
                    messages,
                    reply,
                })
                .unwrap();
            Ok(Box::new(Reply(wait.await.unwrap().into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn scene(format: Format, open: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let key = SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    };
    let settings = Opening {
        affinity: key.clone(),
        format,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("survey".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        tools: vec![delegate_tool()],
        grant: ChildGrant {
            folder: root.to_str().unwrap().into(),
            tools: vec!["delegate".into()],
            limits: Limits {
                turns: 6,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 30_000,
            },
        },
    };
    let (send, mut sends) = mpsc::unbounded_channel();
    let mut parts = Parts::new(
        Arc::new(Script(format, send)),
        Gate::new(Box::new(AllowChild)),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    // 1,240 usable tokens, 620 retained. The opening alone trips the limit
    // once the parent has an answer. The child has its own small request.
    parts.context_window = Some(2480);
    let live = Icarus::new(parts)
        .open(key.clone(), settings, How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    let old = "old route notes ".repeat(300);
    live.say(&old, Delivery::Immediate).await.unwrap();
    let first = sends.recv().await.unwrap();
    assert_eq!(first.messages.len(), 1);
    assert_eq!(first.first, old);
    first
        .reply
        .send(vec![
            Piece::Block(Block::Call {
                id: "survey".into(),
                item_id: None,
                tool: "delegate".into(),
                args: Json(r#"{"name":"east","task":"inspect"}"#.into()),
            }),
            Piece::End(Stop::Calls),
        ])
        .unwrap();
    let child = sends.recv().await.unwrap();
    assert_eq!(child.messages.len(), 1);
    assert_eq!(child.first, "inspect");
    let mut child = Some(child);
    let update = "check east ".repeat(230);
    if open {
        // The update consumes the entire retained budget. Only an anchor
        // can bring the earlier delegate and its pending slot back.
        live.say(&update, Delivery::Immediate).await.unwrap();
    } else {
        child.take().unwrap().answer(RESULT);
    }

    let slot = if open { PENDING_RESULT } else { RESULT };
    let handoff = sends.recv().await.unwrap();
    assert_eq!(handoff.messages.len(), 4 + usize::from(open));
    assert_eq!(handoff.first, old);
    handoff.exchange(format, slot);
    assert!(
        handoff.messages.last().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("concise handoff")
    );
    handoff.answer(SUMMARY);
    let resumed = sends.recv().await.unwrap();
    assert_eq!(resumed.messages.len(), 3 + usize::from(open));
    resumed.exchange(format, slot);
    let summary = resumed.first.clone();
    assert!(summary.starts_with(SUMMARY));
    let mut resets = 0;
    if let Some(child) = child {
        assert!(summary.contains("survey"));
        // The cut keeps the words themselves, not only the list after them.
        assert_eq!(resumed.messages[3]["content"][0]["text"], update);
        assert_eq!(
            resumed.messages[3]["content"][1]["text"],
            "Child work still running. Each result arrives later as a message:\n- \"east\" (call \"survey\")"
        );
        resumed.answer("Waiting for the survey.");
        // Wait for the parent to commit its answer before releasing the child.
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Used(r) if r.reset == Some(Reset::Shortened) => {
                    resets += 1;
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { .. } => panic!("parent ended with an open delegate"),
                _ => {}
            }
        }
        child.answer(RESULT);
        let final_send = sends.recv().await.unwrap();
        assert_eq!(final_send.messages.len(), 6);
        final_send.exchange(format, PENDING_RESULT);
        assert_eq!(final_send.first, summary);
        assert_eq!(final_send.messages[3]["content"][0]["text"], update);
        assert_eq!(final_send.messages[4]["role"], "assistant");
        assert_eq!(final_send.messages[5]["role"], "user");
        assert_eq!(
            session::without_session(
                final_send.messages[5]["content"][0]["text"]
                    .as_str()
                    .unwrap()
            ),
            format!("delegate (survey) Done\n{RESULT}")
        );
        final_send.answer("finished");
    } else {
        resumed.answer("finished");
    }
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Used(r) if r.reset == Some(Reset::Shortened) => resets += 1,
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("finished"));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(resets, 1);
    live.close().await.unwrap();

    let file = FileStore::open(dir.path().join(&key.name)).unwrap();
    let items = Session::open(key, RunId(1), &Gate::new(Box::new(AllowChild)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec();
    let mut calls = vec![];
    let mut pending = vec![];
    let mut cuts = vec![];
    let mut results = vec![];
    for i in &items {
        match &i.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => calls.push(i.seq),
            Entry::Pending { id } => {
                assert_eq!(id, "survey");
                pending.push(i.seq);
            }
            Entry::Shortened(s) => {
                assert_eq!(s.reason, "context limit");
                assert_eq!(s.summary, summary);
                cuts.push((i.seq, s));
            }
            Entry::ChildSettled(c) => {
                assert_eq!(c.call_id, "survey");
                assert_eq!(c.how, ChildHow::Done);
                assert_eq!(c.result, RESULT);
                results.push(i.seq);
            }
            _ => {}
        }
    }
    assert_eq!(calls.len(), 1);
    assert_eq!(cuts.len(), 1);
    assert_eq!(results.len(), 1);
    let (written, shortened) = cuts[0];
    if open {
        assert_eq!(pending.len(), 1);
        assert!(calls[0] < pending[0] && pending[0] <= shortened.cut);
        assert_eq!(shortened.anchors.open_calls, ["survey"]);
        assert!(written < results[0]);
    } else {
        assert!(pending.is_empty());
        assert!(shortened.anchors.open_calls.is_empty());
        assert_eq!(shortened.cut + 1, calls[0]);
        assert!(calls[0] < results[0] && results[0] < written);
    }
}

#[tokio::test]
async fn settled_delegate_and_result_stay_together_at_the_cut() {
    for format in [Format::Messages, Format::Responses] {
        tokio::time::timeout(Duration::from_secs(10), scene(format, false))
            .await
            .unwrap_or_else(|_| panic!("{format:?} settled delegate timed out"));
    }
}

#[tokio::test]
async fn open_delegate_survives_the_cut_and_delivers_once() {
    for format in [Format::Messages, Format::Responses] {
        tokio::time::timeout(Duration::from_secs(10), scene(format, true))
            .await
            .unwrap_or_else(|_| panic!("{format:?} open delegate timed out"));
    }
}
