// SPDX-License-Identifier: AGPL-3.0-only
//! Programs of the model call external tools and keep values for later ones.
//! The program runs in the product's own worker and the server is a real one.
//! Only the model is scripted.
use psys_kit::external::{Link, Server};
use psys_outlets::{
    BoxFuture,
    model::{Answering, Format, Model},
    wire::{affinity, wire},
};
use psys_second_core::{Core, Desk, Settings, notebook, tide};
use psys_session_journal::{
    Begun,
    tools::{Effect, Gone, Identity, Pending, Reopened, Tools},
};
use psys_types::{Block, Cancel, Json, ModelError, Piece, Request, Stop, Wire};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../tools/tests/fixtures/mcp_server.py"
);

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// Runs the next program for each message, then ends the turn.
#[derive(Default)]
struct Keeper {
    programs: Mutex<VecDeque<String>>,
    results: Mutex<Vec<String>>,
    tools: Mutex<Vec<Value>>,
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
            let sent = String::from_utf8(wire.bytes.clone()).unwrap();
            let body: Value = serde_json::from_str(&sent).unwrap();
            let text = |text: &str| vec![Piece::Text(text.into()), Piece::End(Stop::Done)];
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let blocks = last["content"].as_array().cloned().unwrap_or_default();
            let result = blocks.iter().find(|block| block["type"] == "tool_result");
            let pieces = if sent.contains(notebook::INSTRUCTIONS) {
                text(r#"{"facts":[]}"#)
            } else if sent.contains(tide::INSTRUCTIONS) {
                text(r#"{"scene":"Calm."}"#)
            } else if let Some(result) = result {
                let content = &result["content"];
                let shown = content[0]["text"].as_str().or(content.as_str());
                self.results.lock().unwrap().push(shown.unwrap().into());
                text("Finished.")
            } else {
                self.tools.lock().unwrap().push(body["tools"].clone());
                let code = self.programs.lock().unwrap().pop_front().unwrap();
                let call = Block::Call {
                    id: "program".into(),
                    item_id: None,
                    tool: "run_code".into(),
                    args: Json(json!({ "code": code }).to_string()),
                };
                vec![Piece::Block(call), Piece::End(Stop::Calls)]
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

/// These programs touch no file.
struct NoFiles;
impl Tools for NoFiles {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async { Err("no files here".into()) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::DidNotHappen })
    }
}

struct Scene {
    dir: tempfile::TempDir,
    model: Arc<Keeper>,
    remote: Child,
    port: String,
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = self.remote.kill();
        let _ = self.remote.wait();
    }
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut remote = Command::new("python3")
            .arg(FIXTURE)
            .arg(dir.path().join("log"))
            .arg("--http")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        let output = remote.stdout.take().unwrap();
        BufReader::new(output).read_line(&mut port).unwrap();
        Self {
            dir,
            model: Arc::default(),
            remote,
            port: port.trim().into(),
        }
    }

    fn open(&self) -> Core {
        let link = Link::Http {
            url: format!("http://127.0.0.1:{}/mcp", self.port),
            token_env: None,
        };
        let settings = Settings {
            model: "scripted".into(),
            hidden: vec![],
            turns: vec![],
            report: Arc::new(|line| panic!("{line}")),
            servers: vec![Server {
                read_only: ["boats", "meet"].map(Into::into).into(),
                ..Server::new("pier", link)
            }],
            // The program needs no answer, and it cannot ask for one.
            approve: Arc::new(|call| panic!("asked about {call:?}")),
            desk: Some(Desk {
                hands: Arc::new(NoFiles),
                worker: env!("CARGO_BIN_EXE_harbour-worker").into(),
            }),
        };
        Core::open(self.dir.path(), "monday", self.model.clone(), settings).unwrap()
    }

    /// What the model gets back from this program.
    fn run(&self, core: &mut Core, message: &str, code: &str) -> String {
        self.model.programs.lock().unwrap().push_back(code.into());
        assert_eq!(core.say(message).unwrap().answer, "Finished.");
        let result = self.model.results.lock().unwrap().pop().unwrap();
        // The fixed marks around everything a tool returns.
        let inner = result.strip_prefix("<<<TOOL_OUTPUT_DATA_ONLY>>>\n");
        let inner = inner.and_then(|r| r.strip_suffix("\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"));
        inner.unwrap().into()
    }

    fn reached(&self, tool: &str) -> usize {
        let log = std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        let calls = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|m| m["method"] == "tools/call" && m["params"]["name"] == tool);
        calls.count()
    }
}

/// Whether the person's switch allows programs in this test process.
fn on() -> bool {
    std::env::var("PSYCHE_CODE_MODE").as_deref() != Ok("off")
}

#[test]
fn a_program_finds_and_calls_external_tools_side_by_side() {
    if !on() {
        return;
    }
    let scene = Scene::new();
    let mut core = scene.open();
    // Two calls of `meet` only end if the server has both at once.
    let code = r#"
        const external = (name, args) => tools.call("call_tool", {name, arguments: args});
        const found = await tools.call("find_tools", {names: ["pier__boats", "pier__paint_boat"]});
        const met = await Promise.all([external("pier__meet", {}), external("pier__meet", {})]);
        const boats = await external("pier__boats", {});
        const wrong = await external("pier__boats", {cursor: 7});
        const paint = await external("pier__paint_boat", {color: "red"});
        const direct = await tools.call("pier__boats", {});
        return {
            signature: found.data.tools[0].signature,
            met: met.map(r => r.text),
            total: boats.data.items.reduce((sum, boat) => sum + boat.total, 0),
            text: boats.text,
            wrong: [wrong.code, wrong.effect_started, wrong.expected_signature],
            paint: [paint.code, paint.retryable, paint.effect_started, paint.next_step, paint.error],
            direct: [direct.code, direct.next_step],
        };
    "#;
    let result = scene.run(&mut core, "Look at the boats.", code);
    let (json, rest) = result.split_once("\n\n").unwrap();
    let value: Value = serde_json::from_str(json).unwrap();
    let shape =
        "pier__boats(a: {cursor?: string}): {items: {id: string, total: number}[], next?: string}";
    assert_eq!(value["signature"], shape);
    assert_eq!(value["met"], json!(["met", "met"]));
    assert_eq!(
        (&value["total"], &value["text"]),
        (&json!(3), &json!("Two boats."))
    );
    let wrong = json!([
        "invalid_arguments",
        false,
        "pier__boats(a: {cursor?: string})"
    ]);
    assert_eq!(value["wrong"], wrong);
    assert_eq!(value["paint"][0], "needs_approval");
    assert_eq!(value["paint"][2], false);
    let refusal = value["paint"][4].as_str().unwrap();
    assert!(refusal.contains("Make it directly."), "{refusal}");
    let step = r#"Call it as tools.call("call_tool", {name, arguments})."#;
    assert_eq!(value["direct"], json!(["unavailable_tool", step]));
    assert_eq!(rest, "[3 of 7 tool calls did not succeed.]");
    assert_eq!((scene.reached("meet"), scene.reached("paint_boat")), (2, 0));
    core.close().unwrap();
}

#[test]
fn what_programs_keep_ends_with_its_source_and_with_the_session() {
    if !on() {
        return;
    }
    let scene = Scene::new();
    let mut core = scene.open();
    let keep = r#"
        const boats = (await tools.call("call_tool", {name: "pier__boats", arguments: {}})).data;
        store.set("boats", boats.items.map(boat => boat.id));
        return store.keys();
    "#;
    assert_eq!(
        scene.run(&mut core, "Remember the boats.", keep),
        r#"["boats"]"#
    );
    let failed = "store.set('boats', 'lost'); store.set('more', 1); throw new Error('no')";
    assert!(
        scene
            .run(&mut core, "Try it.", failed)
            .contains("Error: no")
    );
    let read = "return [store.get('boats') ?? null, store.keys()]";
    let kept = r#"[["gull","tern"],["boats"]]"#;
    assert_eq!(scene.run(&mut core, "Which boats?", read), kept);
    // A copy made later has the same sources, and more.
    let copy = "store.set('copy', store.get('boats')[0]); store.set('note', 1)";
    scene.run(&mut core, "Copy one.", copy);
    let said = |core: &Core, words: &str| {
        let all = core.messages().unwrap();
        all.into_iter().find(|(_, text)| text == words).unwrap().0
    };

    // Said after the first value was made, so only the copy can hold it.
    core.forget(said(&core, "Try it.")).unwrap();
    assert_eq!(scene.run(&mut core, "And now?", read), kept);
    core.forget(said(&core, "Remember the boats.")).unwrap();
    assert_eq!(scene.run(&mut core, "Still there?", read), "[null,[]]");

    scene.run(&mut core, "Keep a depth.", "store.set('depth', 7)");
    core.hand_over("They looked at boats.").unwrap();
    assert_eq!(scene.run(&mut core, "After a handoff?", read), "[null,[]]");

    scene.run(&mut core, "Keep one more.", "store.set('late', 1)");
    core.close().unwrap();
    let mut core = scene.open();
    assert_eq!(scene.run(&mut core, "After a restart?", read), "[null,[]]");
    core.close().unwrap();

    // Nothing of this ever changed the fixed part.
    let tools = scene.model.tools.lock().unwrap();
    assert!(tools.iter().all(|all| *all == tools[0]));
}
