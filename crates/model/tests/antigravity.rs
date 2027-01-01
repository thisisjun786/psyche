// SPDX-License-Identifier: AGPL-3.0-only
//! The official Antigravity client against a scripted stand-in. Nothing here
//! signs in, reads a credential or reaches a provider.
#![cfg(unix)]
#[allow(dead_code)]
mod ahead;

use ahead::RESET;
use psys_model::{
    Clock, Cutoff, Gateway, Provider, SignIn, Subscription, settle, subscription_diagnostic,
};
use psys_outlets::{
    Cancel,
    model::{Model, ModelError, Piece, Stop},
    usage::Measurement,
};
use psys_types::{
    Affinity, At, Block, ConversationItem, Instructions, Json, Lane, Request, Role, Shape, Tool,
    Usage,
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MODEL: &str = "gemini-4-neon";
const READ: &str = "mcp_psyche_read";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(1)
    }
}

struct Fixture {
    root: tempfile::TempDir,
    seen: Arc<Mutex<Vec<Measurement>>>,
}

impl Fixture {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        for name in accounts.as_object().unwrap().keys() {
            std::fs::create_dir_all(root.path().join(name).join("antigravity-cli")).unwrap();
        }
        std::fs::write(root.path().join("script.json"), accounts.to_string()).unwrap();
        let program = root.path().join("agy");
        let client = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agy_cli.py");
        let folder = root.path().display();
        let text = format!("#!/bin/sh\nexec python3 -I '{client}' '{folder}' \"$@\"\n");
        std::fs::write(&program, text).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            root,
            seen: Arc::default(),
        }
    }

    fn one(replies: Value) -> Self {
        Self::new(json!({"first": {"replies": replies}}))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn settings(&self, accounts: &[&str]) -> Subscription {
        Subscription {
            provider: Provider::Antigravity,
            sign_ins: accounts
                .iter()
                .map(|name| SignIn {
                    account: format!("{name}-label"),
                    directory: Some(self.path(name)),
                    managed: false,
                })
                .collect(),
            pin: None,
            order: accounts
                .iter()
                .map(|name| format!("{name}-label"))
                .collect(),
            program: Some(self.path("agy")),
            state: Some(self.path("state")),
            oauth: None,
            cutoff: Default::default(),
        }
    }

    fn open(&self, accounts: &[&str]) -> Gateway {
        self.open_until(accounts, None)
    }

    /// Like an owner who leaves accounts that could pay at this percentage.
    fn open_until(&self, accounts: &[&str], cutoff: Option<f64>) -> Gateway {
        let mut settings = self.settings(accounts);
        settings.cutoff = cutoff.map(|percent| Cutoff::percent(percent).unwrap());
        let seen = self.seen.clone();
        Gateway::open_subscription(
            &settings,
            "affinity".into(),
            Arc::new(Still),
            move |measured| seen.lock().unwrap().push(measured),
        )
        .unwrap()
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        std::fs::read_to_string(self.path("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }

    /// What the client was last told, as the conversation in its document.
    fn told(&self) -> Value {
        let sent = self.log("request");
        let blocks = sent.last().unwrap()["history"].as_array().unwrap();
        let text = blocks.last().unwrap()[0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap()["conversation"].take()
    }
}

impl Drop for Fixture {
    /// Ended clients still write to the folder.
    fn drop(&mut self) {
        settle(Duration::from_secs(10));
    }
}

/// How Psyche records a tool's text for every provider.
fn data(text: &str) -> String {
    format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\n{text}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>")
}

fn said(role: Role, blocks: Vec<Block>) -> ConversationItem {
    ConversationItem { role, blocks }
}

fn user(text: &str) -> ConversationItem {
    said(Role::User, vec![Block::Text(text.into())])
}

fn result(id: &str, text: &str, error: bool) -> ConversationItem {
    let block = Block::Result {
        id: id.into(),
        text: text.into(),
        error,
    };
    said(Role::User, vec![block])
}

fn request() -> Request {
    Request {
        lane: Lane("test".into()),
        affinity: Affinity::Lane(Lane("test".into())),
        model: MODEL.into(),
        effort: "medium".into(),
        thinking: None,
        max_output: 4096,
        instructions: Instructions {
            fixed: "Fixed instructions.".into(),
            session: "Session note.".into(),
        },
        tools: ["read", "shell"]
            .map(|name| Tool {
                name: name.into(),
                about: format!("About {name}."),
                schema: Json(r#"{"type":"object","properties":{"z":{},"a":{}}}"#.into()),
            })
            .into(),
        messages: vec![user("First")],
        shape: None,
    }
}

async fn pieces(gateway: &Gateway, request: &Request) -> Result<Vec<Piece>, ModelError> {
    let wire = gateway.wire(request)?;
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await?;
    let mut pieces = Vec::new();
    while let Some(piece) = stream.next().await {
        pieces.push(piece?);
    }
    Ok(pieces)
}

struct Answer {
    deltas: Vec<String>,
    blocks: Vec<Block>,
    usage: Usage,
    stop: Stop,
}

async fn ask(gateway: &Gateway, request: &Request) -> Result<Answer, ModelError> {
    let (mut deltas, mut blocks, mut usage) = (Vec::new(), Vec::new(), None);
    for piece in pieces(gateway, request).await? {
        match piece {
            Piece::Text(text) => deltas.push(text),
            Piece::Block(block) => blocks.push(block),
            Piece::Usage(counts) => usage = Some(counts),
            Piece::End(stop) => {
                return Ok(Answer {
                    deltas,
                    blocks,
                    usage: usage.unwrap(),
                    stop,
                });
            }
        }
    }
    panic!("the answer broke off");
}

fn call(answer: &Answer) -> (String, String, String) {
    let call = answer.blocks.iter().find_map(|block| match block {
        Block::Call { id, tool, args, .. } => Some((id.clone(), tool.clone(), args.0.clone())),
        _ => None,
    });
    call.unwrap()
}

/// Record the answer and what follows it.
fn record(request: &mut Request, answer: Answer, next: ConversationItem) {
    let answered = said(Role::Assistant, answer.blocks);
    request.messages.extend([answered, next]);
}

fn stopped(error: ModelError) -> (&'static str, Option<At>) {
    let ModelError::Fatal(reason) = error else {
        panic!("expected a stop, got {error:?}");
    };
    let stop = subscription_diagnostic(&reason).unwrap();
    (stop.text, stop.resumes)
}

fn alive(pid: &Value) -> bool {
    let pid = i32::try_from(pid.as_i64().unwrap()).unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    rustix::process::test_kill_process(pid).is_ok()
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn text_streams_from_the_chosen_model_and_one_client_stays_for_the_next_message() {
    let fixture = Fixture::one(json!([
        {"thought": "hm", "text": ["\n\nHel", "lo"]}, {"text": ["Again"], "usage": [1, 2, 3, 0]}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    // A command of the client is only text here.
    request.messages = vec![user("/compact")];
    let answer = ask(&gateway, &request).await.unwrap();
    assert_eq!(answer.deltas, ["Hel", "lo"]);
    assert_eq!(answer.blocks, [Block::Text("Hello".into())]);
    assert_eq!(answer.stop, Stop::Done);
    let usage = &answer.usage;
    assert_eq!(
        (
            usage.input,
            usage.cache_read,
            usage.cache_write,
            usage.output
        ),
        (Some(10), Some(3), Some(0), Some(7))
    );
    assert_eq!(usage.account.as_deref(), Some("first-label"));
    assert_eq!(
        fixture.told(),
        json!([{"role":"user","content":[{"text":"/compact"}]}])
    );

    record(&mut request, answer, user("Second"));
    let answer = ask(&gateway, &request).await.unwrap();
    assert_eq!(
        (answer.usage.input, answer.usage.output),
        (Some(1), Some(3))
    );
    // The client knows the rest already.
    assert_eq!(
        fixture.told(),
        json!([{"role":"user","content":[{"text":"Second"}]}])
    );

    assert_eq!(fixture.log("launch").len(), 1);
    let sent = fixture.log("request");
    assert_eq!(sent[0]["session"], sent[1]["session"]);
    let options = json!({"model": MODEL, "thought_level": "medium", "mode": "default"});
    assert_eq!(sent[0]["options"], options);
    let system = sent[0]["system"].as_str().unwrap();
    assert!(system.starts_with("Fixed instructions.") && system.contains("Session note."));
}

#[tokio::test]
async fn psyche_receives_each_call_and_the_client_only_the_recorded_result() {
    let args = r#"{"z": 1, "a": 2.50}"#;
    let fixture = Fixture::one(json!([
        {"text": ["Looking"], "calls": [[READ, args], ["mcp_psyche_shell", "{}"]]},
        {"text": ["Done"]}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let first = ask(&gateway, &request).await.unwrap();
    assert_eq!(first.stop, Stop::Calls);
    assert_eq!(first.blocks[0], Block::Text("Looking".into()));
    let (id, tool, arguments) = call(&first);
    assert_eq!((&*tool, &*arguments), ("read", args));
    // Nothing is answered until Psyche has checked, run and recorded the call.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        (fixture.log("result").len(), fixture.log("request").len()),
        (0, 1)
    );

    let long = "x".repeat(400_000);
    record(&mut request, first, result(&id, &long, false));
    let second = ask(&gateway, &request).await.unwrap();
    let (next, tool, _) = call(&second);
    assert_eq!(tool, "shell");
    assert_ne!(id, next);
    // Both calls came from one request, which is counted once.
    assert_eq!(
        (second.usage.input, second.usage.output),
        (Some(0), Some(0))
    );
    record(
        &mut request,
        second,
        result(&next, "denied by policy", true),
    );
    let last = ask(&gateway, &request).await.unwrap();
    assert_eq!(
        (last.blocks, last.usage.input),
        (vec![Block::Text("Done".into())], Some(10))
    );

    let results = fixture.log("result");
    assert_eq!(results[0]["result"]["content"][0]["text"], *data(&long));
    assert_eq!(results[1]["result"]["isError"], true);
    assert_eq!(fixture.log("launch").len(), 1);
    let offered = &fixture.log("request")[0]["tools"];
    let schema = json!({"type":"object","properties":{"z":{},"a":{}}});
    assert_eq!(offered.as_array().unwrap().len(), 2);
    assert_eq!(
        offered[0],
        json!({"name":"read","description":"About read.","inputSchema":schema})
    );
}

#[tokio::test]
async fn the_client_may_run_nothing_of_its_own() {
    // A tool that asks is refused, and the answer goes on.
    let fixture = Fixture::one(json!([
        {"calls": [["run_command", "{}"], ["mcp_other_read", "{}"], ["mcp_psyche_other", "{}"]]},
        {"calls": [["list_resources", "{}"]], "silent": ["list_resources"]},
        {"text": ["Done"]}
    ]));
    let gateway = fixture.open(&["first"]);
    let answer = ask(&gateway, &request()).await.unwrap();
    assert_eq!(answer.blocks, [Block::Text("Done".into())]);
    let asked = fixture.log("permission");
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|one| one["allowed"] == false));

    // A tool that ran without asking ends the client.
    let fixture = Fixture::one(json!([
        {"calls": [["run_command", "{}"]], "silent": ["run_command"]}, {"text": ["Done"]}
    ]));
    let error = ask(&fixture.open(&["first"]), &request())
        .await
        .err()
        .unwrap();
    assert!(stopped(error).0.contains("does not manage"));

    // The client uses its default agent, with every tool, if it cannot load
    // the one it is told to use. Nothing of its answer counts.
    let replies = json!([{"text": ["Hello"]}, {"calls": [[READ, "{}"]]}]);
    let script = json!({"first": {"default_agent": true, "replies": replies}});
    let fixture = Fixture::new(script);
    let gateway = fixture.open(&["first"]);
    for _ in 0..2 {
        let error = ask(&gateway, &request()).await.err().unwrap();
        assert!(stopped(error).0.contains("does not manage"));
    }
    assert!(fixture.log("result").is_empty());
}

#[tokio::test]
async fn a_changed_conversation_model_or_tool_starts_a_new_client_from_the_journal() {
    let fixture = Fixture::one(json!(vec![json!({"text": ["Answer"]}); 5]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let answer = ask(&gateway, &request).await.unwrap();
    record(&mut request, answer, user("Second"));
    let mut launches = 1;
    let mut fresh = async |request: &Request| {
        ask(&gateway, request).await.unwrap();
        launches += 1;
        assert_eq!(fixture.log("launch").len(), launches);
        fixture.told()
    };
    let mut other = request.clone();
    other.model = "gemini-4-carbon".into();
    assert_eq!(fresh(&other).await.as_array().unwrap().len(), 3);
    let mut other = request.clone();
    other.tools.pop();
    fresh(&other).await;
    // Psyche shortened the conversation.
    let mut other = request.clone();
    other.messages[0] = user("Summary");
    let told = fresh(&other).await;
    let expected = json!([
        {"role":"user","content":[{"text":"Summary"}]},
        {"role":"assistant","content":[{"text":"Answer"}]},
        {"role":"user","content":[{"text":"Second"}]}
    ]);
    assert_eq!(told, expected);
    // The unchanged conversation still has its own client.
    ask(&gateway, &request).await.unwrap();
    assert_eq!(fixture.log("launch").len(), 4);
}

#[tokio::test]
async fn an_interrupted_call_continues_in_a_new_client_with_its_recorded_result() {
    let fixture = Fixture::one(json!([
        {"calls": [[READ, "{\"a\":1}"]]}, {"text": ["Done"]}
    ]));
    let mut request = request();
    let answer = ask(&fixture.open(&["first"]), &request).await.unwrap();
    let (id, ..) = call(&answer);
    record(&mut request, answer, result(&id, "found", false));
    let answer = ask(&fixture.open(&["first"]), &request).await.unwrap();
    assert_eq!(answer.blocks, [Block::Text("Done".into())]);
    let told = fixture.told();
    let called = json!({"call":{"id":id,"name":"read","arguments":{"a":1}}});
    assert_eq!(told[1]["content"], json!([called]));
    let known = json!({"result":{"id":id,"text":data("found"),"error":false}});
    assert_eq!(told[2]["content"], json!([known]));
}

#[tokio::test]
async fn a_client_that_went_on_without_the_result_is_replaced() {
    let fixture = Fixture::one(json!([
        {"calls": [[READ, "{}"]], "impatient": 0.1}, {"text": ["Without it"]}, {"text": ["Done"]}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let answer = ask(&gateway, &request).await.unwrap();
    let (id, ..) = call(&answer);
    until("still waiting", || fixture.log("request").len() == 2).await;
    record(&mut request, answer, result(&id, "found", false));
    let answer = ask(&gateway, &request).await.unwrap();
    assert_eq!(answer.blocks, [Block::Text("Done".into())]);
    assert_eq!(fixture.log("launch").len(), 2);
    assert!(fixture.told().to_string().contains("found"));
}

#[tokio::test]
async fn a_shaped_answer_arrives_as_its_json_text() {
    let fixture = Fixture::one(json!([
        {"text": ["```json\n", "{\"b\": 1.50}", "\n```"]},
        {"text": ["Draft"], "calls": [[READ, "{}"]]},
        {"text": ["I cannot"]}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let schema = r#"{"type":"object","properties":{"b":{"type":"number"}},"required":["b"]}"#;
    request.shape = Some(Shape {
        name: "answer".into(),
        schema: Json(schema.into()),
        tries: 1,
    });
    let answer = ask(&gateway, &request).await.unwrap();
    assert_eq!(answer.deltas, [r#"{"b": 1.50}"#]);
    assert_eq!(answer.blocks, [Block::Text(r#"{"b": 1.50}"#.into())]);
    let system = &fixture.log("request")[0]["system"];
    assert!(system.as_str().unwrap().contains(r#""required":["b"]"#));

    record(&mut request, answer, user("Again"));
    let answer = ask(&gateway, &request).await.unwrap();
    assert!(answer.deltas.is_empty() && answer.blocks.len() == 1);
    let (id, ..) = call(&answer);
    record(&mut request, answer, result(&id, "found", false));
    let error = ask(&gateway, &request).await.err().unwrap();
    assert!(matches!(error, ModelError::MalformedStream(_)), "{error:?}");
    assert_eq!(fixture.log("launch").len(), 1);
}

#[tokio::test]
async fn stopping_cancels_the_request_and_leaves_no_process_or_file() {
    let fixture = Fixture::one(json!([{"text": ["partial"], "helper": true, "hang": true}]));
    let gateway = fixture.open(&["first"]);
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await.unwrap();
    assert!(matches!(stream.next().await, Some(Ok(Piece::Text(_)))));
    until("no helper", || !fixture.log("helper").is_empty()).await;
    cancel.cancel();
    let started = Instant::now();
    assert!(matches!(
        stream.next().await,
        Some(Err(ModelError::Cancelled))
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    let launch = &fixture.log("launch")[0];
    let helper = &fixture.log("helper")[0]["helper"];
    let gone = || !alive(&launch["pid"]) && !alive(helper);
    until("still running", gone).await;
    assert_eq!(fixture.log("cancel").len(), 1);
    let folder = Path::new(launch["cwd"].as_str().unwrap());
    until("still there", || !folder.exists()).await;
}

#[tokio::test]
async fn dropping_the_gateway_ends_a_client_that_waits_for_a_result() {
    let fixture = Fixture::one(json!([{"calls": [[READ, "{}"]]}]));
    let gateway = fixture.open(&["first"]);
    ask(&gateway, &request()).await.unwrap();
    let launch = &fixture.log("launch")[0];
    assert!(alive(&launch["pid"]));
    drop(gateway);
    until("still running", || !alive(&launch["pid"])).await;
    assert_eq!(fixture.log("cancel").len(), 1);
    assert!(fixture.log("result").is_empty());
    let folder = Path::new(launch["cwd"].as_str().unwrap());
    until("still there", || !folder.exists()).await;
}

#[tokio::test]
async fn the_client_gets_no_key_and_only_documented_options() {
    let fixture = Fixture::one(json!([{"text": ["Hello"]}]));
    ask(&fixture.open(&["first"]), &request()).await.unwrap();
    let launch = &fixture.log("launch")[0];
    let folder = fixture.path("first");
    let expected = [
        "acp",
        "--gemini-dir",
        folder.to_str().unwrap(),
        "--agent",
        "psyche",
        "--disable-telemetry",
        "--include-default-customizations=false",
    ];
    assert_eq!(launch["args"], json!(expected));
    assert_eq!(launch["mode"], 0o700);
    let names = launch["env"].as_object().unwrap().keys();
    let private = ["KEY", "TOKEN", "GEMINI", "GOOGLE", "CARGO"];
    let leaked: Vec<_> = names
        .filter(|name| private.iter().any(|part| name.contains(part)))
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");

    let login = |account| fixture.settings(&["first"]).login(account).unwrap();
    let login = login(Some("first-label"));
    assert_eq!(login.get_program(), fixture.path("agy"));
    let args: Vec<_> = login.get_args().collect();
    assert_eq!(
        args,
        ["acp", "--gemini-dir", folder.to_str().unwrap(), "--login"]
    );
}

#[tokio::test]
async fn a_spent_plan_hands_over_and_the_last_one_stops_with_its_reset() {
    let quota =
        json!({"error": {"code": -32603, "message": "quota: buy more, person@example.invalid"}});
    let fixture = Fixture::new(json!({
        "first": {"left": 0, "replies": [quota]}, "second": {"replies": [{"text": ["Hello"]}, quota, quota]}
    }));
    let gateway = fixture.open(&["first", "second"]);
    let answer = ask(&gateway, &request()).await.unwrap();
    assert_eq!(answer.usage.account.as_deref(), Some("second-label"));
    // The same words also describe a busy server while the plan has room.
    let error = ask(&gateway, &request()).await.err().unwrap();
    assert!(matches!(error, ModelError::Later { .. }), "{error:?}");
    // The plan runs out during the next request.
    std::fs::write(fixture.path("second.left"), "0").unwrap();
    let error = ask(&gateway, &request()).await.err().unwrap();
    let (text, resumes) = stopped(error);
    assert!(text.contains("reached its limit"));
    assert_eq!(resumes, Some(At(*RESET * 1000)));
    // A refusal closes the first account until its reset, and nothing else did.
    let sent = fixture.log("request");
    let asked: Vec<_> = sent
        .iter()
        .map(|r| r["account"].as_str().unwrap())
        .collect();
    assert_eq!(asked, ["first", "second", "second", "second"]);
    // Another group of models has its own limit.
    let mut other = request();
    other.model = "claude-opus-5-5".into();
    assert!(matches!(
        ask(&gateway, &other).await,
        Err(ModelError::Later { .. })
    ));
}

/// Let the client go on with paid credits past a limit.
fn allow_credits(fixture: &Fixture) {
    let settings = fixture.path("first/antigravity-cli/settings.json");
    std::fs::write(settings, r#"{"useG1Credits": true}"#).unwrap();
}

#[tokio::test]
async fn paid_credits_and_unknown_plans_keep_no_request_back() {
    for script in [
        json!({"left": 2}),
        json!({"left": 0}),
        // An API key or a cloud project has no plan to report.
        json!({"usage_text": "### Session"}),
    ] {
        let mut first = script.clone();
        first["replies"] = json!([{"text": ["One"]}, {"text": ["Two"]}]);
        let fixture = Fixture::new(json!({"first": first}));
        allow_credits(&fixture);
        ask(&fixture.open(&["first"]), &request()).await.unwrap();
        // The limits are not even read before a request.
        assert!(fixture.log("usage").is_empty());
        // An owner's cutoff closes only what it can read.
        let guarded = ask(&fixture.open_until(&["first"], Some(98.0)), &request()).await;
        if script["left"].is_null() {
            guarded.unwrap();
        } else {
            let (text, _) = stopped(guarded.err().unwrap());
            assert!(text.contains("reached its limit"));
            assert_eq!(fixture.log("request").len(), 1);
        }
    }
}

#[tokio::test]
async fn a_cutoff_is_checked_before_every_request() {
    let fixture = Fixture::new(json!({
        "first": {"left": 5, "replies": [{"text": ["One"]}, {"text": ["Two"]}]}
    }));
    allow_credits(&fixture);
    let gateway = fixture.open_until(&["first"], Some(98.0));
    let mut request = request();
    let answer = ask(&gateway, &request).await.unwrap();
    record(&mut request, answer, user("Second"));
    std::fs::write(fixture.path("first.left"), "0").unwrap();
    let error = ask(&gateway, &request).await.err().unwrap();
    assert!(stopped(error).0.contains("reached its limit"));
    assert_eq!(fixture.log("request").len(), 1);
}

#[tokio::test]
async fn failures_keep_their_class_and_never_show_provider_text() {
    let fixture = Fixture::new(json!({"first": {"signed_out": true}}));
    let error = ask(&fixture.open(&["first"]), &request())
        .await
        .err()
        .unwrap();
    assert!(!format!("{error:?}").contains("person"));
    assert!(stopped(error).0.contains("Sign in"));
    assert!(fixture.settings(&["first"]).standings()[0].needs_sign_in);

    let fixture = Fixture::new(json!({"first": {"old": true}}));
    let error = ask(&fixture.open(&["first"]), &request())
        .await
        .err()
        .unwrap();
    assert!(stopped(error).0.contains("Install or update"));

    let failed = |message: &str| json!({"error": {"code": -32603, "message": message}});
    let fixture = Fixture::one(json!([
        failed("marker The input token count exceeds the maximum number of tokens allowed"),
        failed("marker The response was blocked by content safety filters."),
        failed("marker something else"),
        {"text": ["Cut"], "stop": "max_tokens"}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut results = Vec::new();
    for _ in 0..3 {
        results.push(ask(&gateway, &request()).await.err().unwrap());
    }
    assert!(!format!("{results:?}").contains("marker"));
    assert!(matches!(
        &results[..],
        [
            ModelError::TooLong,
            ModelError::Refused(_),
            ModelError::Later { .. }
        ]
    ));
    assert_eq!(ask(&gateway, &request()).await.unwrap().stop, Stop::CutOff);

    let mut unknown = request();
    unknown.model = "gemini-9".into();
    let mut level = request();
    level.effort = "max".into();
    for (refused, why) in [(unknown, "Unknown model"), (level, "thinking setting")] {
        let error = ask(&gateway, &refused).await.err().unwrap();
        assert!(
            matches!(&error, ModelError::Refused(text) if text.contains(why)),
            "{error:?}"
        );
    }
    assert_eq!(fixture.log("request").len(), 4);
}
