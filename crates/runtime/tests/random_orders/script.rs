// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::model::{Answering, Model};
use psys_session_journal::{Begun, tools::*};
use std::{io::Write, path::PathBuf};
use tokio::sync::Notify;

pub(super) fn opening(dir: &Path, format: Format) -> Opening {
    let mut tools = vec![psys_runtime::delegate_tool()];
    for name in ["read", "write"] {
        tools.push(Tool {
            name: name.into(),
            about: name.into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        });
    }
    Opening {
        affinity: parent(),
        format,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 512,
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

struct Stream(std::vec::IntoIter<Piece>);
impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move { self.0.next().map(Ok) })
    }
}

pub(super) struct Script {
    format: Format,
    calls: [usize; 5],
    pub pair: Option<[usize; 2]>,
    pub entered: [Notify; 3],
    pub release: [Notify; 3],
}

impl Script {
    pub fn new(plan: &Plan) -> Self {
        Self {
            format: plan.format,
            calls: plan.calls,
            pair: None,
            entered: Default::default(),
            release: Default::default(),
        }
    }

    fn call(&self, i: usize) -> Piece {
        let id = IDS[i];
        let (tool, args) = match i {
            WRITE => (
                "write",
                serde_json::json!({"path":"note.txt","content":"x"}),
            ),
            READ => ("read", serde_json::json!({"path":"map.txt"})),
            _ => (
                "delegate",
                serde_json::json!({"name":id,"task":format!("inspect {id}"),"tools":[]}),
            ),
        };
        Piece::Block(Block::Call {
            id: id.into(),
            item_id: (self.format == Format::Responses).then(|| format!("fc_{id}")),
            tool: tool.into(),
            args: Json(args.to_string()),
        })
    }

    fn check_results(&self, wire: &Wire) {
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        let results: Vec<_> = match self.format {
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
        assert_eq!(results, self.calls.map(|i| IDS[i]));
    }

    fn successive(&self, wire: &Wire, text: &str, [first, second]: [usize; 2]) -> Vec<Piece> {
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        let blocks: Vec<_> = match self.format {
            Format::Messages => body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|m| m["content"].as_array().unwrap())
                .collect(),
            Format::Responses => body["input"].as_array().unwrap().iter().collect(),
        };
        let mut slots = vec![];
        for b in blocks {
            let (id, value) = match b["type"].as_str() {
                Some("tool_use") => (&b["id"], &b["name"]),
                Some("function_call") => (&b["call_id"], &b["name"]),
                Some("tool_result") => (&b["tool_use_id"], &b["content"]),
                Some("function_call_output") => (&b["call_id"], &b["output"]),
                _ => {
                    assert!(slots.len().is_multiple_of(2));
                    continue;
                }
            };
            slots.push((
                id.as_str().unwrap(),
                crate::session::without_session(value.as_str().unwrap()),
            ));
        }
        let a = IDS[first];
        let b = IDS[second];
        let first_result = format!("{a} clear");
        let second_result = format!("{b} clear");
        let complete = slots.len() == 4;
        for result in [&first_result, &second_result] {
            assert_eq!(text.matches(result.as_str()).count(), usize::from(complete));
        }
        assert_eq!(text.matches(UPDATE).count(), usize::from(!slots.is_empty()));
        if slots.is_empty() {
            return vec![self.call(first), Piece::End(Stop::Calls)];
        }
        let pending = format!(
            "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{PENDING_RESULT}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
        );
        let mut expected = vec![(a, "delegate".to_owned()), (a, pending)];
        if !complete {
            assert_eq!(slots, expected);
            return vec![self.call(second), Piece::End(Stop::Calls)];
        }
        let framed = format!(
            "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{second_result}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
        );
        expected.extend([(b, "delegate".to_owned()), (b, framed)]);
        assert_eq!(slots, expected);
        // Even if the older child finished first, its late note cannot
        // separate the second call from its provider result.
        let late = format!("delegate ({a}) Done\\n{first_result}");
        assert!(text.find(&second_result).unwrap() < text.find(&late).unwrap());
        vec![Piece::Text(DONE.into()), Piece::End(Stop::Done)]
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = std::str::from_utf8(&wire.plain).unwrap();
            let done = |s: &str| vec![Piece::Text(s.into()), Piece::End(Stop::Done)];
            let pieces = if !text.contains(GOAL) {
                let i = IDS[..3]
                    .iter()
                    .position(|id| text.contains(&format!("inspect {id}")))
                    .unwrap();
                self.entered[i].notify_one();
                self.release[i].notified().await;
                done(&format!("{} clear", IDS[i]))
            } else if let Some(pair) = self.pair {
                self.successive(wire, text, pair)
            } else if !text.contains(UPDATE) {
                let mut calls = self.calls.map(|i| self.call(i)).to_vec();
                calls.push(Piece::End(Stop::Calls));
                calls
            } else {
                self.check_results(wire);
                assert_eq!(text.matches(UPDATE).count(), 1);
                done(if text.contains("update accepted") {
                    DONE
                } else {
                    "update accepted"
                })
            };
            Ok(Box::new(Stream(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

pub(super) struct Hands(pub PathBuf);
struct Worker(Option<PathBuf>);

impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let path = match begun.call().tool.as_str() {
            "read" => None,
            "write" => Some(self.0.clone()),
            other => panic!("{other}"),
        };
        Box::pin(async move { Ok(Box::new(Worker(path)) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async {
            if self.0.exists() {
                Effect::Happened
            } else {
                Effect::DidNotHappen
            }
        })
    }
}

impl Pending for Worker {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [1 + u8::from(self.0.is_some()); 16],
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
            if let Some(path) = &self.0 {
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap();
                writeln!(file, "x").unwrap();
                file.sync_all().unwrap();
                ActResult::Completed("saved".into())
            } else {
                ActResult::Completed("map loaded".into())
            }
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("unexpected stop")
    }
}
