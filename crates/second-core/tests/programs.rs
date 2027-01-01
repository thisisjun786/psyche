// SPDX-License-Identifier: AGPL-3.0-only
//! The model runs one program over this product's files. The program runs for
//! real, in the product's own worker. Nothing here comes from the first core.
use psys_kit::code_mode::CodeMode;
use psys_outlets::{
    BoxFuture,
    model::{Answering, Format, Model},
    script::{ScriptReply, ScriptStep, Scripts},
    wire::{affinity, wire},
};
use psys_second_core::{Core, Desk, Settings, notebook, tide};
use psys_session_journal::{
    Begun,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::{ActResult, Block, Cancel, Json, ModelError, Piece, Request, Stop, Wire};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

/// Twelve logs in memory. `write` counts, so a refused one shows.
#[derive(Clone, Default)]
struct Shelf(Arc<Mutex<Vec<String>>>);
struct Job(ActResult);

impl Tools for Shelf {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let call = begun.call();
        self.0.lock().unwrap().push(call.tool.clone());
        let args: Value = serde_json::from_str(&call.args).unwrap();
        let log = args["path"].as_str().unwrap();
        let depth = if log == "log7" { "deep" } else { "shallow" };
        let job = Job(ActResult::Completed(format!("{log} {depth} water")));
        Box::pin(async move { Ok(Box::new(job) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}
impl Pending for Job {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [3; 16],
        }
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}
impl Running for Job {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let result = self.0.clone();
        Box::pin(async { result })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

const PROGRAM: &str = r#"
    const logs = Array.from({length: 12}, (_, n) => "log" + n);
    const pages = tools.parallel(logs.map(path => ({tool: "read", args: {path}})));
    const deep = pages.filter(page => page.ok && page.text.includes("deep")).map(page => page.text);
    const kept = tools.call("write", {path: "deep", content: deep.join()});
    // It reads a conversation, and this program has one of its own.
    const back = tools.call("look_back", {query: "water"});
    return "Found: " + deep.join() + (kept.ok ? "" : ". Not kept.") + (back.ok ? " Looked back." : "");
"#;

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// Runs the program, then repeats what it returned.
#[derive(Default)]
struct Provider(Mutex<Vec<String>>);
impl Model for Provider {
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
            let pieces = if sent.contains(notebook::INSTRUCTIONS) {
                vec![
                    Piece::Text(r#"{"facts":[]}"#.into()),
                    Piece::End(Stop::Done),
                ]
            } else if sent.contains(tide::INSTRUCTIONS) {
                vec![
                    Piece::Text(r#"{"scene":"Calm."}"#.into()),
                    Piece::End(Stop::Done),
                ]
            } else {
                let mut chats = self.0.lock().unwrap();
                chats.push(sent);
                if chats.len() == 1 {
                    let call = Block::Call {
                        id: "logs".into(),
                        item_id: None,
                        tool: "run_code".into(),
                        args: Json(json!({ "code": PROGRAM }).to_string()),
                    };
                    vec![Piece::Block(call), Piece::End(Stop::Calls)]
                } else {
                    vec![Piece::Text("Log seven.".into()), Piece::End(Stop::Done)]
                }
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn open(dir: &Path, provider: &Arc<Provider>, shelf: &Shelf) -> Core {
    let settings = Settings {
        model: "scripted".into(),
        hidden: Vec::new(),
        turns: Vec::new(),
        report: Arc::new(|line| eprintln!("{line}")),
        servers: vec![],
        approve: Arc::new(|_| false),
        desk: Some(Desk {
            hands: Arc::new(shelf.clone()),
            worker: env!("CARGO_BIN_EXE_harbour-worker").into(),
        }),
    };
    Core::open(dir, "logs", provider.clone(), settings).unwrap()
}

/// Whether the person's switch allows programs in this test process.
fn on() -> bool {
    std::env::var("PSYCHE_CODE_MODE").as_deref() != Ok("off")
}

#[test]
fn a_program_filters_the_products_files_without_new_permission() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let shelf = Shelf::default();
    let mut core = open(dir.path(), &provider, &shelf);
    let reply = core.say("Which log mentions deep water?").unwrap();
    assert_eq!(reply.answer, "Log seven.");
    core.close().unwrap();
    // The saved conversation opens with the same tools.
    let mut core = open(dir.path(), &provider, &shelf);
    core.say("Thank you.").unwrap();
    core.close().unwrap();

    let chats = provider.0.lock().unwrap();
    assert_eq!(chats.len(), 3);
    let offered = |chat: &str| chat.contains(r#""name":"run_code","description""#);
    for chat in chats.iter() {
        assert_eq!(offered(chat), on(), "{chat}");
        assert!(chat.contains(r#""name":"look_back","description""#));
    }
    // Writing needs the person here, and a program cannot ask.
    let reads = if on() { 12 } else { 0 };
    assert_eq!(*shelf.0.lock().unwrap(), vec!["read"; reads]);
    let found = chats[1].contains("Found: log7 deep water. Not kept.");
    assert_eq!(found, on(), "{}", chats[1]);
    assert!(!chats[1].contains("shallow"), "{}", chats[1]);
    // The arguments of the call hold the words once.
    assert!(!chats[1].contains("Not kept. Looked back."), "{}", chats[1]);
}

/// The example is the first program a model imitates, so it has to work.
#[tokio::test]
async fn the_example_in_the_tool_description_runs() {
    let about = psys_runtime::code_tool(false).about;
    let example = about.split_once("Example:\n").unwrap().1;
    let (example, _) = example.split_once("\nYou see only").unwrap();
    let worker = env!("CARGO_BIN_EXE_harbour-worker").into();
    let mut program = CodeMode::new(worker)
        .start(example, Default::default())
        .unwrap();
    let ScriptStep::Calls(calls) = program.next(vec![]).await else {
        panic!("the example makes calls")
    };
    assert_eq!(calls.len(), 2);
    let reply = |text: &str| ScriptReply {
        ok: true,
        text: text.into(),
        ..ScriptReply::default()
    };
    let usual = reply(r#"{"port": 80, "notes": "long"}"#);
    let other = reply(r#"{"port": 81, "notes": "long"}"#);
    let end = program.next(vec![usual, other]).await;
    let output = r#"[["b.json",81]]"#.into();
    assert_eq!(
        end,
        ScriptStep::Done {
            output,
            store: Default::default()
        }
    );
}

#[test]
fn the_persons_switch_turns_programs_off() {
    let test = "a_program_filters_the_products_files_without_new_permission";
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("PSYCHE_CODE_MODE", "off")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && said.contains("1 passed"), "{run:?}");
}
