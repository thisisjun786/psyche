// SPDX-License-Identifier: AGPL-3.0-only
//! A core without Psyche Core gets external tools from the kit alone.
use psys_kit::external::{CALL, FIND, Link, Server};
use psys_outlets::{
    BoxFuture,
    model::{Answering, Format, Model},
    wire::{affinity, wire},
};
use psys_second_core::{Core, Settings};
use psys_types::{Block, Call, Cancel, Json, ModelError, Piece, Request, Stop, Wire};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../tools/tests/fixtures/mcp_server.py"
);

/// Looks up the paint tool and uses it, once per message of the keeper.
#[derive(Default)]
struct Keeper(Mutex<Vec<Value>>);

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Keeper {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Messages, &affinity(request, b"test"))
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
            let call = |tool: &str, args: Value| {
                let block = Block::Call {
                    id: tool.into(),
                    item_id: None,
                    tool: tool.into(),
                    args: Json(args.to_string()),
                };
                vec![Piece::Block(block), Piece::End(Stop::Calls)]
            };
            let text = |text: &str| vec![Piece::Text(text.into()), Piece::End(Stop::Done)];
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let last = last["content"].to_string();
            let pieces = if body["tools"].as_array().is_none_or(Vec::is_empty) {
                // The notebook asks for itself.
                text(r#"{"facts":[]}"#)
            } else if last.contains("pier__paint_boat") {
                let args = json!({"name":"pier__paint_boat","arguments":{"color":"red"}});
                call(CALL, args)
            } else if last.contains("tool_result") {
                text("Finished.")
            } else {
                call(FIND, json!({"query":"paint"}))
            };
            if body["tools"].as_array().is_some_and(|all| !all.is_empty()) {
                self.0.lock().unwrap().push(body);
            }
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn open(dir: &Path, model: &Arc<Keeper>, yes: bool, asked: &Arc<Mutex<Vec<Call>>>) -> Core {
    let log = dir.join("log").display().to_string();
    let link = Link::Stdio {
        command: "python3".into(),
        args: vec![FIXTURE.into(), log],
        env: vec![],
    };
    let asked = asked.clone();
    let settings = Settings {
        model: "scripted".into(),
        hidden: vec![],
        turns: vec![],
        report: Arc::new(|line| panic!("{line}")),
        desk: None,
        servers: vec![Server::new("pier", link)],
        approve: Arc::new(move |call| {
            asked.lock().unwrap().push(call.clone());
            yes
        }),
    };
    Core::open(dir, "monday", model.clone(), settings).unwrap()
}

#[test]
fn the_keeper_decides_about_each_call_of_an_external_tool() {
    let dir = tempfile::tempdir().unwrap();
    let (model, asked) = (Arc::new(Keeper::default()), Arc::default());
    let painted = || {
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap_or_default();
        log.matches("tools/call").count()
    };
    let mut core = open(dir.path(), &model, false, &asked);
    assert_eq!(core.say("Paint my boat.").unwrap().answer, "Finished.");
    assert_eq!((asked.lock().unwrap().len(), painted()), (1, 0));
    core.close().unwrap();

    let mut core = open(dir.path(), &model, true, &asked);
    assert_eq!(core.say("Paint it now.").unwrap().answer, "Finished.");
    assert_eq!((asked.lock().unwrap().len(), painted()), (2, 1));
    core.close().unwrap();
    assert!(asked.lock().unwrap().iter().all(|call| call.tool == CALL));

    // Two openings and two lookups later the fixed part is still the same.
    let sent = model.0.lock().unwrap();
    assert_eq!(sent.len(), 6);
    for body in sent.iter() {
        assert_eq!(body["tools"].to_string(), sent[0]["tools"].to_string());
        assert_eq!(body["system"].to_string(), sent[0]["system"].to_string());
    }
    // The two of the kit stand beside the ones that look back, delete and read the manual.
    assert_eq!(sent[0]["tools"].as_array().unwrap().len(), 5);
}
