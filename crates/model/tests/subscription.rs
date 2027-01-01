// SPDX-License-Identifier: AGPL-3.0-only
//! The Claude subscription connection against a scripted client. Nothing here
//! signs in, reads a credential or reaches a provider.
#![cfg(unix)]
#[allow(dead_code)]
mod ahead;

use ahead::{RESET, date};
use psys_model::{Clock, Cutoff, Gateway, Provider, SignIn, Subscription, subscription_diagnostic};
use psys_outlets::{
    Cancel,
    model::{Model, ModelError, Piece, Stop},
    usage::Measurement,
};
use psys_types::{
    Affinity, At, Block, ConversationItem, Instructions, Json, Lane, Owner, Request, Role,
    SessionKey, Shape, Tool,
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MODEL: &str = "claude-opus-5-6";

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
        let script = json!({"accounts": accounts});
        std::fs::write(root.path().join("script.json"), script.to_string()).unwrap();
        let program = root.path().join("claude");
        let client = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude_cli.py");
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

    fn settings(&self, accounts: &[&str]) -> Subscription {
        Subscription {
            provider: Provider::Claude,
            sign_ins: accounts
                .iter()
                .map(|name| SignIn {
                    account: format!("{name}-label"),
                    directory: Some(self.root.path().join(name)),
                    managed: false,
                })
                .collect(),
            pin: None,
            order: accounts
                .iter()
                .map(|name| format!("{name}-label"))
                .collect(),
            program: Some(self.root.path().join("claude")),
            state: Some(self.root.path().join("state")),
            oauth: None,
            cutoff: Default::default(),
        }
    }

    fn open(&self, accounts: &[&str]) -> Gateway {
        self.open_with(&self.settings(accounts))
    }

    fn open_with(&self, settings: &Subscription) -> Gateway {
        let seen = self.seen.clone();
        Gateway::open_subscription(
            settings,
            "affinity".into(),
            Arc::new(Still),
            move |measured| seen.lock().unwrap().push(measured),
        )
        .unwrap()
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        std::fs::read_to_string(self.root.path().join("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }

    /// Launches that hold a conversation, without the sign-in checks.
    fn clients(&self) -> Vec<Value> {
        let mut launches = self.log("launch");
        launches.retain(|launch| {
            let args = launch["args"].as_array().unwrap();
            args.iter().any(|arg| arg == "--include-partial-messages")
        });
        launches
    }

    fn accounts(&self) -> Vec<Option<String>> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|m| m.usage.account.clone()).collect()
    }
}

fn request() -> Request {
    Request {
        lane: Lane("test".into()),
        affinity: Affinity::Lane(Lane("test".into())),
        model: MODEL.into(),
        effort: "high".into(),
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
        messages: vec![said(Role::User, vec![Block::Text("First".into())])],
        shape: None,
    }
}

fn said(role: Role, blocks: Vec<Block>) -> ConversationItem {
    ConversationItem { role, blocks }
}

fn results(answers: &[(&str, &str, bool)]) -> ConversationItem {
    let blocks = answers.iter().map(|(id, text, error)| Block::Result {
        id: (*id).into(),
        text: (*text).into(),
        error: *error,
    });
    said(Role::User, blocks.collect())
}

fn text(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop":"end_turn"})
}

fn call(id: &str, tool: &str) -> Value {
    json!({"type":"tool_use","id":id,"name":format!("mcp__psyche__{tool}"),"input":{"z":1,"a":2}})
}

fn calls(ids: &[(&str, &str)]) -> Value {
    let content: Vec<_> = ids.iter().map(|(id, tool)| call(id, tool)).collect();
    json!({"content":content,"stop":"tool_use"})
}

fn limited(extra: Value) -> Value {
    let mut info = json!({"status":"rejected","resetsAt":*RESET,"rateLimitType":"five_hour",
        "overageStatus":"rejected","isUsingOverage":false});
    for (key, value) in extra.as_object().unwrap() {
        info[key] = value.clone();
    }
    json!({"limits":info,"error":{"api_error_status":429,"api_error":"usage_limit_reached",
        "api_error_type":"rate_limit_error"}})
}

/// Send one request and return its blocks, as a journal would record them.
async fn ask(gateway: &Gateway, request: &Request) -> Result<(Vec<Block>, Stop), ModelError> {
    let wire = gateway.wire(request)?;
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await?;
    let mut blocks = Vec::new();
    while let Some(piece) = stream.next().await {
        match piece? {
            Piece::Block(block) => blocks.push(block),
            Piece::End(stop) => return Ok((blocks, stop)),
            Piece::Text(_) | Piece::Usage(_) => {}
        }
    }
    panic!("the answer broke off");
}

/// Ask, then record the answer and the next message.
async fn turn(gateway: &Gateway, request: &mut Request, next: ConversationItem) -> Stop {
    let (blocks, stop) = ask(gateway, request).await.unwrap();
    request
        .messages
        .extend([said(Role::Assistant, blocks), next]);
    stop
}

fn alive(pid: &Value) -> bool {
    let pid = i32::try_from(pid.as_i64().unwrap()).unwrap();
    rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
}

async fn gone(pid: &Value) {
    let started = Instant::now();
    while alive(pid) {
        assert!(started.elapsed() < Duration::from_secs(10), "still running");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn one_client_serves_tool_calls_and_later_messages_without_running_a_tool() {
    let fixture = Fixture::one(json!([
        calls(&[("a", "read"), ("b", "shell")]),
        text("Done"),
        text("Again")
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let answers = results(&[("b", "denied", true), ("a", "contents", false)]);
    assert_eq!(turn(&gateway, &mut request, answers).await, Stop::Calls);
    // Psyche sees its own tool names and the exact arguments.
    let Block::Call { tool, args, .. } = &request.messages[1].blocks[0] else {
        panic!("expected a call");
    };
    let args: Value = serde_json::from_str(&args.0).unwrap();
    assert_eq!((tool.as_str(), args), ("read", json!({"z":1,"a":2})));
    let next = said(Role::User, vec![Block::Text("Second".into())]);
    assert_eq!(turn(&gateway, &mut request, next).await, Stop::Done);
    ask(&gateway, &request).await.unwrap();

    let clients = fixture.clients();
    assert_eq!(clients.len(), 1);
    let sent = fixture.log("request");
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["system"], "Fixed instructions.\n\nSession note.");
    // Each result answers its own call, whatever order it was recorded in.
    let answered = &sent[1]["messages"][2]["content"];
    assert_eq!(answered[0]["tool_use_id"], "a");
    assert_eq!(
        answered[0]["content"][0]["text"],
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\ncontents\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );
    assert_eq!(
        answered[1]["content"][0]["text"],
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\ndenied\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );
    assert_eq!(answered[1]["is_error"], true);
    assert_eq!(sent[2]["messages"][4]["content"][0]["text"], "Second");

    let seen = fixture.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for measured in seen.iter() {
        let usage = &measured.usage;
        assert_eq!(usage.account.as_deref(), Some("first-label"));
        assert_eq!(usage.model.as_deref(), Some(MODEL));
        assert_eq!((usage.input, usage.cache_read), (Some(10), Some(3)));
        assert_eq!((usage.cache_write, usage.output), (Some(5), Some(7)));
    }
}

#[tokio::test]
async fn a_finished_background_call_gives_way_to_a_conversation_that_waits() {
    let fixture = Fixture::one(Value::Array(vec![text("Yes"); 11]));
    let gateway = fixture.open(&["first"]);
    let session = |name: &str| {
        let mut request = request();
        request.affinity = Affinity::Session(SessionKey {
            owner: Owner::new("app", "person", "agent").unwrap(),
            name: name.into(),
        });
        request.messages[0].blocks = vec![Block::Text(name.into())];
        request
    };
    let next = || said(Role::User, vec![Block::Text("Next".into())]);
    let mut talk = session("talk");
    turn(&gateway, &mut talk, next()).await;
    // More background calls than clients are kept.
    for i in 0..5 {
        let mut once = request();
        once.messages[0].blocks = vec![Block::Text(format!("Background {i}"))];
        ask(&gateway, &once).await.unwrap();
    }
    turn(&gateway, &mut talk, next()).await;
    let clients = fixture.clients();
    assert_eq!(clients.len(), 6, "the conversation kept its client");
    assert!(alive(&clients[0]["pid"]));
    gone(&clients[1]["pid"]).await;

    // Among conversations the oldest still ends first.
    for name in ["b", "c", "d", "e"] {
        ask(&gateway, &session(name)).await.unwrap();
    }
    gone(&clients[0]["pid"]).await;
}

#[tokio::test]
async fn the_client_gets_no_key_no_tools_of_its_own_and_every_guard() {
    // Run this test in a child process, so no other test sees the variables.
    let name = "the_client_gets_no_key_no_tools_of_its_own_and_every_guard";
    if std::env::var_os("SUBSCRIPTION_ENV_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("SUBSCRIPTION_ENV_CHILD", "1")
            .env("ANTHROPIC_API_KEY", "marker")
            .env("ANTHROPIC_AUTH_TOKEN", "marker")
            .env("ANTHROPIC_BASE_URL", "marker")
            .env("ANTHROPIC_MODEL", "marker")
            .env("ANTHROPIC_CUSTOM_HEADERS", "marker")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "marker")
            .env("CLAUDE_CODE_USE_BEDROCK", "marker")
            .env("CLAUDE_CODE_USE_VERTEX", "marker")
            .env("CLAUDE_CODE_USE_FOUNDRY", "marker")
            .env("CLAUDECODE", "marker")
            .env("ICARUS_API_KEY", "marker")
            .env("PSYCHE_KEY_ONE", "marker")
            .env("CLAUDE_CONFIG_DIR", "/marker")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let fixture = Fixture::one(json!([text("Done")]));
    ask(&fixture.open(&["first"]), &request()).await.unwrap();
    let launches = fixture.log("launch");
    assert_eq!(launches.len(), 2);
    for launch in &launches {
        assert!(!launch["env"].to_string().contains("marker"));
        // Its working folder holds the conversation.
        assert_eq!(launch["mode"], 0o700);
        let directory = launch["env"]["CLAUDE_CONFIG_DIR"].as_str().unwrap();
        assert!(directory.ends_with("/first"));
    }
    assert_eq!(launches[0]["args"], json!(["auth", "status", "--json"]));
    let env = &launches[1]["env"];
    for (name, value) in [
        ("DISABLE_COMPACT", "1"),
        ("DISABLE_AUTO_COMPACT", "1"),
        ("CLAUDE_CODE_TOTAL_TOKENS_REMINDER", "off"),
        ("ENABLE_TOOL_SEARCH", "false"),
        ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
        ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_NO_MODEL_FALLBACK", "1"),
        ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "4096"),
    ] {
        assert_eq!(env[name], value, "{name}");
    }
    // Whether fast mode answers is between the account and its provider.
    assert!(env["CLAUDE_CODE_DISABLE_FAST_MODE"].is_null());
    let args: Vec<_> = launches[1]["args"].as_array().unwrap().iter().collect();
    let value = |name: &str| args[args.iter().position(|a| *a == name).unwrap() + 1];
    assert_eq!(value("--tools"), "");
    assert_eq!(value("--setting-sources"), "");
    assert_eq!(value("--allowedTools"), "mcp__psyche");
    assert_eq!(value("--effort"), "high");
    assert!(args.iter().any(|a| *a == "--strict-mcp-config"));
    // Other users can list arguments. Instructions and messages stay out.
    let shown = launches[1]["args"].to_string();
    assert!(!shown.contains("instructions") && !shown.contains("First"));
    // Schemas keep the order the prompt cache was written with.
    let raw = std::fs::read_to_string(fixture.root.path().join("log.jsonl")).unwrap();
    assert!(raw.contains(r#""properties": {"z": {}, "a": {}}"#));
}

#[tokio::test]
async fn a_changed_history_starts_a_new_client_from_the_recorded_conversation() {
    let fixture = Fixture::one(json!([
        text("Secret plan"),
        calls(&[("a", "read")]),
        text("After"),
        text("Last")
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let next = said(Role::User, vec![Block::Text("Second".into())]);
    turn(&gateway, &mut request, next).await;
    // The journal masked the answer, so the old client may not continue.
    request.messages[1].blocks = vec![Block::Text("[masked] plan".into())];
    turn(&gateway, &mut request, results(&[("a", "contents", false)])).await;
    assert_eq!(fixture.clients().len(), 2);

    // Text beside a result has no exact place in an open turn.
    let last = request.messages.last_mut().unwrap();
    last.blocks.push(Block::Text("Also this".into()));
    let next = said(Role::User, vec![Block::Text("Third".into())]);
    turn(&gateway, &mut request, next).await;
    assert_eq!(fixture.clients().len(), 3);
    // Changed instructions also need a new client.
    request.instructions.session = "Other note.".into();
    ask(&gateway, &request).await.unwrap();
    assert_eq!(fixture.clients().len(), 4);
    drop(gateway);
    for client in fixture.clients() {
        assert!(!alive(&client["pid"]));
    }

    let sent = fixture.log("request");
    let messages = |index: usize| sent[index]["messages"].clone();
    assert!(!messages(1).to_string().contains("Secret"));
    assert_eq!(messages(1)[1]["content"][0]["text"], "[masked] plan");
    assert_eq!(messages(1)[2]["content"][0]["text"], "Second");
    let interrupted = messages(2);
    assert_eq!(interrupted.as_array().unwrap().len(), 5);
    assert_eq!(interrupted[3]["content"][0]["name"], "mcp__psyche__read");
    assert_eq!(
        interrupted[4]["content"][0]["content"],
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\ncontents\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );
    assert_eq!(interrupted[4]["content"][1]["text"], "Also this");
    assert_eq!(messages(3).as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn a_reached_limit_moves_to_the_next_sign_in_and_then_stops() {
    let fixture = Fixture::new(json!({
        "first": {"replies": [calls(&[("a", "read")]), limited(json!({}))]},
        "second": {"replies": [text("From second"), limited(json!({}))]}
    }));
    let gateway = fixture.open(&["first", "second"]);
    let mut request = request();
    turn(&gateway, &mut request, results(&[("a", "contents", false)])).await;
    // The first sign-in reaches its limit in the middle of a tool round.
    let next = said(Role::User, vec![Block::Text("Second".into())]);
    turn(&gateway, &mut request, next).await;
    let moved = fixture.log("request").pop().unwrap();
    assert_eq!(moved["account"], "second");
    assert_eq!(
        moved["messages"][2]["content"][0]["content"],
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\ncontents\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );

    let error = ask(&gateway, &request).await.unwrap_err();
    let ModelError::Fatal(reason) = &error else {
        panic!("expected a stop, got {error:?}");
    };
    let stop = subscription_diagnostic(reason).unwrap();
    assert!(stop.text.contains("limit"));
    assert_eq!(stop.resumes, Some(At(*RESET * 1000)));
    assert!(!reason.contains("label") && !reason.contains("example"));
    // Nothing more is sent, by this process or by the next one.
    let sent = fixture.log("request").len();
    assert_eq!(ask(&gateway, &request).await.unwrap_err(), error);
    let reopened = fixture.open(&["first", "second"]);
    assert_eq!(ask(&reopened, &request).await.unwrap_err(), error);
    assert_eq!(fixture.log("request").len(), sent);

    let accounts = fixture.accounts();
    assert_eq!(accounts[0].as_deref(), Some("first-label"));
    assert_eq!(accounts[1].as_deref(), Some("second-label"));
    let seen = fixture.seen.lock().unwrap();
    assert_eq!(
        (seen[2].usage.input, seen[2].usage.output),
        (Some(0), Some(0))
    );
}

#[tokio::test]
async fn extra_usage_goes_on_until_a_refusal_or_the_owners_cutoff() {
    // Each report arrives with a complete answer. The flag tells whether the
    // next request leaves under a cutoff at 98 percent.
    for (report, leaves) in [
        (
            json!({"status":"rejected","overageStatus":"allowed","isUsingOverage":true}),
            true,
        ),
        (
            json!({"status":"allowed","overageStatus":"allowed","overageInUse":true}),
            true,
        ),
        (
            json!({"status":"allowed_warning","overageStatus":"allowed","utilization":0.98}),
            true,
        ),
        (
            json!({"status":"allowed_warning","overageStatus":"allowed","utilization":0.97}),
            false,
        ),
        (
            json!({"status":"allowed_warning","overageStatus":"allowed","utilization":1.0}),
            true,
        ),
        (
            json!({"status":"allowed_warning","overageStatus":"allowed"}),
            false,
        ),
        (
            json!({"status":"allowed_warning","overageStatus":"allowed","utilization":0.8}),
            false,
        ),
        // Without extra usage the provider itself stops at the limit.
        (
            json!({"status":"allowed_warning","overageStatus":"rejected","utilization":0.99}),
            false,
        ),
        (json!({"status":"allowed","overageStatus":"allowed"}), false),
    ] {
        for (tools, guarded) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut first = if tools {
                calls(&[("a", "read")])
            } else {
                text("One")
            };
            first["limits"] = report.clone();
            first["limits"]["resetsAt"] = json!(*RESET);
            let fixture = Fixture::new(json!({
                "first": {"replies": [first, text("Two")]},
                "second": {"replies": [text("Two")]}
            }));
            let mut settings = fixture.settings(&["first", "second"]);
            settings.cutoff = guarded.then(|| Cutoff::percent(98.0).unwrap());
            let gateway = fixture.open_with(&settings);
            let mut request = request();
            let next = if tools {
                results(&[("a", "contents", false)])
            } else {
                said(Role::User, vec![Block::Text("Second".into())])
            };
            turn(&gateway, &mut request, next).await;
            ask(&gateway, &request).await.unwrap();
            let sent = fixture.log("request");
            let used = |name: &str| sent.iter().filter(|r| r["account"] == name).count();
            let expected = if leaves && guarded { (1, 1) } else { (2, 0) };
            assert_eq!(
                (used("first"), used("second")),
                expected,
                "{report} {tools} {guarded}"
            );
        }
    }
}

#[tokio::test]
async fn a_spent_allowance_without_extra_usage_moves_the_next_request() {
    let mut first = text("One");
    first["limits"] = json!({"status":"rejected","overageStatus":"rejected","resetsAt":*RESET,
        "rateLimitType":"five_hour"});
    let fixture = Fixture::new(json!({
        "first": {"replies": [first]},
        "second": {"replies": [text("Two")]}
    }));
    let gateway = fixture.open(&["first", "second"]);
    let mut request = request();
    let next = said(Role::User, vec![Block::Text("Second".into())]);
    turn(&gateway, &mut request, next).await;
    ask(&gateway, &request).await.unwrap();
    let asked: Vec<_> = fixture.log("request");
    let asked: Vec<_> = asked.iter().map(|r| r["account"].as_str()).collect();
    assert_eq!(asked, [Some("first"), Some("second")]);
}

#[tokio::test]
async fn a_long_context_model_and_every_effort_reach_the_client() {
    for (model, effort) in [
        ("claude-opus-5-6[1m]", "high"),
        ("opus[1m]", "max"),
        ("claude-haiku-5-5", "low"),
    ] {
        let fixture = Fixture::one(json!([text("Fine")]));
        let mut request = request();
        request.model = model.into();
        request.effort = effort.into();
        ask(&fixture.open(&["first"]), &request).await.unwrap();
        let args = fixture.clients()[0]["args"].clone();
        let args: Vec<_> = args.as_array().unwrap().iter().collect();
        let value = |name: &str| args[args.iter().position(|a| *a == name).unwrap() + 1];
        assert_eq!(
            (value("--model"), value("--effort")),
            (&json!(model), &json!(effort))
        );
    }
}

#[tokio::test]
async fn an_effort_that_the_client_ignores_is_reported_before_a_request() {
    let fixture = Fixture::one(json!([text("Fine")]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    request.effort = "minimal".into();
    let error = ask(&gateway, &request).await.unwrap_err();
    assert!(
        matches!(&error, ModelError::Refused(why) if why.contains("thinking setting")),
        "{error:?}"
    );
    // The client was asked. Its own words can name the account.
    assert!(fixture.clients()[0]["args"].to_string().contains("minimal"));
    assert!(fixture.log("request").is_empty());
    request.effort = "low".into();
    ask(&gateway, &request).await.unwrap();
}

#[tokio::test]
async fn a_limit_on_one_model_family_leaves_the_others_open() {
    let fixture = Fixture::one(json!([
        limited(json!({"rateLimitType":"seven_day_opus"})),
        text("Fine")
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    assert!(matches!(
        ask(&gateway, &request).await,
        Err(ModelError::Fatal(_))
    ));
    request.model = "claude-haiku-5-5".into();
    ask(&gateway, &request).await.unwrap();
    assert_eq!(fixture.log("request").len(), 2);
}

#[tokio::test]
async fn a_new_session_goes_to_the_account_with_the_most_room() {
    let usage = |short: f64, week: f64| {
        json!({"five_hour":{"utilization":short,"resets_at":format!("{}T00:00:00.12+00:00", date(*RESET))},
            "seven_day":{"utilization":week,"resets_at":format!("{}T00:00:00+00:00", date(*RESET + 86400))},
            "seven_day_opus":null,"extra_usage":{"is_enabled":true}})
    };
    let fixture = Fixture::new(json!({
        "full": {"replies": [], "usage": usage(10.0, 98.0)},
        "busy": {"replies": [], "usage": usage(70.0, 20.0)},
        "calm": {"replies": [text("Now")], "usage": usage(10.0, 30.0)}
    }));
    let mut settings = fixture.settings(&["full", "busy", "calm"]);
    settings.order.clear();
    let seen = fixture.seen.clone();
    let emit = move |measured| seen.lock().unwrap().push(measured);
    let gateway =
        Gateway::open_subscription(&settings, String::new(), Arc::new(Still), emit).unwrap();
    ask(&gateway, &request()).await.unwrap();
    assert_eq!(fixture.accounts(), [Some("calm-label".into())]);
    // A reading closes no account, even one that would spend extra usage next.
    let standings = settings.standings();
    assert_eq!(
        (standings[0].used, standings[0].limits.len()),
        (Some(0.98), 0)
    );
    assert_eq!(standings[1].used, Some(0.7));
    assert!(standings[1].limits.is_empty() && !standings[1].needs_sign_in);
}

#[tokio::test]
async fn only_a_subscription_sign_in_is_used() {
    let expired = json!({"error":{"api_error_status":401,"api_error_type":"authentication_error"}});
    let fixture = Fixture::new(json!({
        "console": {"replies": [], "auth": {"loggedIn":true,"authMethod":"api_key","apiProvider":"firstParty"}},
        "cloud": {"replies": [], "auth": {"loggedIn":true,"authMethod":"claude.ai","apiProvider":"bedrock"}},
        "none": {"replies": [], "auth": {"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}},
        "expired": {"replies": [expired, expired]},
        "good": {"replies": [text("Fine")]}
    }));
    let unusable = ["console", "cloud", "none", "expired"];
    let error = ask(&fixture.open(&unusable), &request()).await.unwrap_err();
    let ModelError::Fatal(reason) = error else {
        panic!("expected a stop, got {error:?}");
    };
    assert!(
        subscription_diagnostic(&reason)
            .unwrap()
            .text
            .contains("Sign in")
    );
    assert_eq!(fixture.log("request").len(), 1);
    let all = [&unusable[..], &["good"]].concat();
    ask(&fixture.open(&all), &request()).await.unwrap();
    let last = fixture.accounts().pop().unwrap();
    assert_eq!(last.as_deref(), Some("good-label"));
}

#[tokio::test]
async fn failures_keep_their_class_and_never_show_provider_text() {
    let failed = |status: u16, kind: &str, text: &str| json!({"error":{"api_error_status":status,"api_error_type":kind,"result":text}});
    let refused = |reason: &str| ModelError::Refused(reason.into());
    let later = ModelError::Later { after_ms: None };
    for (reply, expected) in [
        (
            json!({"error":{"terminal_reason":"prompt_too_long"}}),
            ModelError::TooLong,
        ),
        (
            failed(400, "invalid_request_error", "private"),
            refused("Invalid model input"),
        ),
        (
            failed(404, "not_found_error", "model: private"),
            later.clone(),
        ),
        (failed(529, "overloaded_error", "private"), later.clone()),
        // A busy provider is not a used-up subscription.
        (failed(429, "rate_limit_error", "private"), later.clone()),
        (json!({"exit":true}), later.clone()),
        (
            json!({"content":[{"type":"text","text":"half"}],"die":true}),
            later,
        ),
    ] {
        let fixture = Fixture::one(json!([reply, text("Recovered")]));
        let gateway = fixture.open(&["first"]);
        let error = ask(&gateway, &request()).await.unwrap_err();
        if reply["error"]["api_error_status"] == 404 {
            assert!(matches!(
                error,
                ModelError::Refused(_) | ModelError::Fatal(_)
            ));
        } else {
            assert_eq!(error, expected, "{reply}");
        }
        assert!(!format!("{error:?}").contains("private"));
        // Only a refusal proves that no tokens were used.
        let known = matches!(error, ModelError::TooLong | ModelError::Refused(_));
        let seen = fixture.seen.lock().unwrap().remove(0);
        if known {
            assert_eq!(seen.usage.input, Some(0), "{reply}");
        } else if reply["die"].is_null() {
            assert_eq!(seen.usage.input, None, "{reply}");
            assert_eq!(seen.usage.output, None, "{reply}");
        }
        gone(&fixture.clients()[0]["pid"]).await;
        ask(&gateway, &request()).await.unwrap();
    }
    let extra = failed(
        429,
        "rate_limit_error",
        "Extra usage is required for long context",
    );
    let fixture = Fixture::one(json!([extra]));
    let error = ask(&fixture.open(&["first"]), &request())
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Fatal(reason) if reason.contains("extra usage")));
    assert_eq!(fixture.log("request").len(), 1);
}

#[tokio::test]
async fn an_unmanaged_tool_key_or_model_stops_the_client() {
    for account in [
        json!({"extra_tools":["Bash"]}),
        json!({"extra_tools":["mcp__other__read"]}),
        json!({"key_source":"ANTHROPIC_API_KEY"}),
        json!({"replies":[{"model":"claude-haiku-5-5","content":[],"stop":"end_turn"}]}),
    ] {
        let mut account = account;
        if account["replies"].is_null() {
            account["replies"] = json!([{"hang":true}]);
        }
        let fixture = Fixture::new(json!({"first": account}));
        let error = ask(&fixture.open(&["first"]), &request())
            .await
            .unwrap_err();
        assert!(matches!(error, ModelError::Fatal(_)), "{error:?}");
        gone(&fixture.clients()[0]["pid"]).await;
    }
}

#[tokio::test]
async fn a_call_the_client_would_answer_itself_starts_a_new_one() {
    let unknown = json!({"content":[{"type":"tool_use","id":"a","name":"invented","input":{}}],
        "stop":"tool_use","pause":true});
    let mut skipped = calls(&[("a", "read")]);
    skipped["skip_calls"] = json!(true);
    // In the second case the old client asks once more before Psyche notices.
    for (first, extra) in [(unknown, 0), (skipped, 1)] {
        let mut replies = vec![first];
        replies.extend((0..extra).map(|_| text("Unrecorded")));
        replies.push(text("Recorded"));
        let fixture = Fixture::one(json!(replies));
        let gateway = fixture.open(&["first"]);
        let mut request = request();
        turn(
            &gateway,
            &mut request,
            results(&[("a", "no such tool", true)]),
        )
        .await;
        // Let the old client run ahead before the results arrive.
        while fixture.log("request").len() < 1 + extra {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (blocks, _) = ask(&gateway, &request).await.unwrap();
        assert_eq!(blocks, [Block::Text("Recorded".into())]);
        assert_eq!(fixture.clients().len(), 2);
        let sent = fixture.log("request").pop().unwrap();
        assert_eq!(
            sent["messages"][2]["content"][0]["content"],
            "<<<TOOL_OUTPUT_DATA_ONLY>>>\nno such tool\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
        );
    }
}

#[tokio::test]
async fn a_shaped_answer_arrives_as_its_json_text() {
    let answer = json!({"content":[{"type":"text","text":"Here it is:"},
        {"type":"tool_use","id":"s","name":"StructuredOutput","input":{"ok":true}}],"stop":"tool_use"});
    let fixture = Fixture::one(json!([answer]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    request.tools.clear();
    request.effort = "none".into();
    request.shape = Some(Shape {
        name: "answer".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
        tries: 1,
    });
    let (blocks, stop) = ask(&gateway, &request).await.unwrap();
    assert_eq!(stop, Stop::Done);
    assert_eq!(blocks, [Block::Text(r#"{"ok": true}"#.into())]);
    let client = &fixture.clients()[0];
    assert_eq!(client["env"]["MAX_THINKING_TOKENS"], "0");
    assert!(client["env"]["CLAUDE_CODE_DISABLE_THINKING"].is_null());
    // A shaped answer has no next message to wait for.
    gone(&client["pid"]).await;
}

#[tokio::test]
async fn stopping_ends_the_client_and_its_helpers() {
    for stage in ["cancel", "drop", "waiting"] {
        let replies = if stage == "waiting" {
            json!([calls(&[("a", "read")])])
        } else {
            json!([{"hang":true}])
        };
        let fixture = Fixture::new(json!({"first": {"replies": replies, "helper": true}}));
        let gateway = fixture.open(&["first"]);
        let wire = gateway.wire(&request()).unwrap();
        let cancel = Cancel::default();
        if stage == "waiting" {
            ask(&gateway, &request()).await.unwrap();
        } else {
            let send = gateway.send(&wire, &cancel);
            let asked = async {
                while fixture.log("request").is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if stage == "cancel" {
                    cancel.cancel();
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                sent = send => assert_eq!(sent.err(), Some(ModelError::Cancelled)),
                () = asked => {}
            }
        }
        let client = fixture.clients().pop().unwrap();
        let helper = fixture.log("helper").pop().unwrap();
        let folder = PathBuf::from(client["cwd"].as_str().unwrap());
        if stage == "waiting" {
            assert!(alive(&client["pid"]));
        }
        drop(gateway);
        // The client is reaped before drop returns, so no zombie remains.
        assert!(!alive(&client["pid"]), "{stage}");
        gone(&helper["helper"]).await;
        assert!(!folder.exists());
        if stage == "cancel" {
            let seen = fixture.seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            // The provider may have charged for it. Unknown is not zero.
            assert_eq!(seen[0].usage.input, None);
        }
    }
}

#[tokio::test]
async fn sign_ins_are_only_named_and_login_runs_the_official_client() {
    let fixture = Fixture::one(json!([text("Fine")]));
    let directory = fixture.root.path().join("first");
    std::fs::create_dir(&directory).unwrap();
    let credential = directory.join(".credentials.json");
    std::fs::write(&credential, "private-token").unwrap();
    let before = std::fs::metadata(&credential).unwrap().modified().unwrap();
    ask(&fixture.open(&["first"]), &request()).await.unwrap();
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    let after = std::fs::metadata(&credential).unwrap().modified().unwrap();
    assert_eq!(before, after);
    let log = std::fs::read_to_string(fixture.root.path().join("log.jsonl")).unwrap();
    assert!(!log.contains("private-token"));

    let settings = fixture.settings(&["first"]);
    let mut login = settings.login(Some("first-label")).unwrap();
    assert!(login.output().unwrap().status.success());
    let launch = fixture.log("launch").pop().unwrap();
    assert_eq!(launch["args"], json!(["auth", "login", "--claudeai"]));
    assert_eq!(
        launch["env"]["CLAUDE_CONFIG_DIR"],
        directory.to_str().unwrap()
    );
    assert!(settings.login(Some("other")).is_err());
}

#[test]
fn a_missing_client_or_invalid_sign_in_is_a_configuration_error() {
    let fixture = Fixture::one(json!([]));
    let open = |settings: &Subscription| {
        Gateway::open_subscription(settings, String::new(), Arc::new(Still), |_| {}).is_ok()
    };
    let good = fixture.settings(&["first"]);
    assert!(open(&good));
    for break_it in [
        (|s| s.program = Some("/missing/claude".into())) as fn(&mut Subscription),
        |s| s.program = Some("claude".into()),
        |s| s.sign_ins.clear(),
        |s| s.sign_ins[0].account = " ".into(),
        |s| s.sign_ins[0].directory = Some("relative".into()),
    ] {
        let mut settings = good.clone();
        break_it(&mut settings);
        assert!(!open(&settings));
    }
}
