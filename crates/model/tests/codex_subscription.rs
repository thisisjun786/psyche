// SPDX-License-Identifier: AGPL-3.0-only
//! The ChatGPT subscription through a scripted `codex` client. Nothing here
//! signs in, reads a credential or reaches a provider.
#![cfg(unix)]
#[allow(dead_code)]
mod ahead;

use ahead::RESET;
use psys_model::{Clock, Cutoff, Gateway, Provider, SignIn, Subscription, subscription_diagnostic};
use psys_outlets::{
    Cancel,
    model::{Model, ModelError, Piece, Stop},
    usage::Measurement,
};
use psys_types::{
    Affinity, At, Block, ConversationItem, Instructions, Json, Lane, Request, Role, Shape, Tool,
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MODEL: &str = "gpt-6.2-sol";
const CREDENTIAL: &str = "credential-marker";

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
            let folder = root.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("auth.json"), CREDENTIAL).unwrap();
            // The person's own setup. None of it may reach the client.
            std::fs::write(folder.join("config.toml"), "own = 1").unwrap();
            std::fs::write(folder.join("AGENTS.md"), "own").unwrap();
        }
        let script = json!({"accounts": accounts});
        std::fs::write(root.path().join("script.json"), script.to_string()).unwrap();
        let program = root.path().join("codex");
        let client = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_cli.py");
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
            provider: Provider::Codex,
            sign_ins: accounts
                .iter()
                .map(|name| SignIn {
                    account: format!("{name}-label"),
                    directory: Some(self.root.path().join(name)),
                    managed: false,
                })
                .collect(),
            pin: None,
            order: vec![],
            program: Some(self.root.path().join("codex")),
            state: Some(self.root.path().join("state")),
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
        // The listed order decides here. Choosing by room has its own tests.
        settings.order = settings
            .sign_ins
            .iter()
            .map(|s| s.account.clone())
            .collect();
        let seen = self.seen.clone();
        Gateway::open_subscription(&settings, "affinity".into(), Arc::new(Still), move |m| {
            seen.lock().unwrap().push(m)
        })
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

    /// The account that each request to the provider went to.
    fn asked(&self) -> Vec<String> {
        let sent = self.log("request");
        let account = |r: &Value| r["account"].as_str().unwrap().to_owned();
        sent.iter().map(account).collect()
    }
}

fn said(role: Role, blocks: Vec<Block>) -> ConversationItem {
    ConversationItem { role, blocks }
}

fn user(text: &str) -> ConversationItem {
    said(Role::User, vec![Block::Text(text.into())])
}

fn results(answers: &[(&str, &str, bool)]) -> ConversationItem {
    let blocks = answers.iter().map(|(id, text, error)| Block::Result {
        id: (*id).into(),
        text: (*text).into(),
        error: *error,
    });
    said(Role::User, blocks.collect())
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
        messages: vec![user("First")],
        shape: None,
    }
}

fn window(percent: u64) -> Value {
    json!({"limitId":"codex","primary":
        {"usedPercent":percent,"windowDurationMins":300,"resetsAt":*RESET}})
}

fn limited() -> Value {
    json!({"limits": window(100), "error": "usageLimitExceeded"})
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

/// Independent cases run at once. Each has its own client and folder.
async fn all<F: Future<Output = ()> + Send + 'static>(cases: impl IntoIterator<Item = F>) {
    let mut running = tokio::task::JoinSet::new();
    for case in cases {
        running.spawn(case);
    }
    while let Some(done) = running.join_next().await {
        done.unwrap();
    }
}

/// Ask, then record the answer and the next message.
async fn turn(gateway: &Gateway, request: &mut Request, next: ConversationItem) -> Stop {
    let (blocks, stop) = ask(gateway, request).await.unwrap();
    request
        .messages
        .extend([said(Role::Assistant, blocks), next]);
    stop
}

fn stopped(error: &ModelError) -> &'static str {
    let ModelError::Fatal(reason) = error else {
        panic!("expected a stop, got {error:?}");
    };
    subscription_diagnostic(reason).unwrap().text
}

async fn gone(pid: &Value) {
    let pid = i32::try_from(pid.as_i64().unwrap()).unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    let started = Instant::now();
    while rustix::process::test_kill_process(pid).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(10), "still running");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn one_client_serves_tool_calls_and_later_messages_without_running_a_tool() {
    let args = r#"{"z": 1, "a": 2.50}"#;
    let fixture = Fixture::one(json!([
        {"text": "Looking", "calls": [["a", "read", args], ["b", "shell", "{}"]]},
        {"text": "Done"}, {"text": "Again"}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let (blocks, stop) = ask(&gateway, &request).await.unwrap();
    assert_eq!(stop, Stop::Calls);
    let calls: Vec<_> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Call { id, tool, args, .. } => Some((&**id, &**tool, &*args.0)),
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("a", "read", args), ("b", "shell", "{}")]);
    // The client's own notes stay out of the journal.
    assert!(!format!("{blocks:?}").contains("internal_"));
    // Nothing is answered until Psyche has checked, run and recorded the calls.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fixture.log("request").len(), 1);

    let long = "x".repeat(400_000);
    let answers = results(&[("b", "denied by policy", true), ("a", &long, false)]);
    let answered = said(Role::Assistant, blocks);
    request.messages.extend([answered, answers]);
    assert_eq!(
        turn(&gateway, &mut request, user("Second")).await,
        Stop::Done
    );
    ask(&gateway, &request).await.unwrap();

    assert_eq!(fixture.log("home").len(), 1);
    let sent = fixture.log("request");
    assert_eq!(sent.len(), 3);
    let thread = &sent[0]["thread"];
    assert_eq!(
        thread["baseInstructions"],
        "Fixed instructions.\n\nSession note."
    );
    let names: Vec<_> = thread["dynamicTools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(names, ["read", "shell"]);
    assert_eq!(sent[0]["options"], json!({"effort": "high"}));
    let output = |call: &str| {
        let history = sent[1]["history"].as_array().unwrap();
        let found = history
            .iter()
            .find(|i| i["type"] == "function_call_output" && i["call_id"] == call);
        found.unwrap()["output"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        output("b"),
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\ndenied by policy\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );
    assert_eq!(
        output("a"),
        format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\n{long}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>")
    );
    let last = sent[2]["history"].as_array().unwrap().last().unwrap();
    assert_eq!(last["content"][0]["text"], "Second");

    let seen = fixture.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for measured in seen.iter() {
        let usage = &measured.usage;
        assert_eq!(usage.account.as_deref(), Some("first-label"));
        assert_eq!((usage.input, usage.cache_read), (Some(10), Some(3)));
        assert_eq!((usage.cache_write, usage.output), (Some(5), Some(7)));
    }
}

#[tokio::test]
async fn the_client_gets_no_key_no_setup_of_the_person_and_every_guard() {
    // Run this test in a child process, so no other test sees the variables.
    let name = "the_client_gets_no_key_no_setup_of_the_person_and_every_guard";
    if std::env::var_os("SUBSCRIPTION_ENV_CHILD").is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", name])
            .env("SUBSCRIPTION_ENV_CHILD", "1");
        for key in [
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "OPENAI_ORGANIZATION",
            "CODEX_API_KEY",
            "CODEX_ACCESS_TOKEN",
            "CODEX_HOME",
            "AZURE_OPENAI_API_KEY",
            "ICARUS_API_KEY",
            "PSYCHE_KEY_ONE",
        ] {
            child.env(key, "/marker");
        }
        assert!(child.status().unwrap().success());
        return;
    }
    let fixture = Fixture::one(json!([{"text": "Done"}]));
    ask(&fixture.open(&["first"]), &request()).await.unwrap();
    let launches = fixture.log("launch");
    assert_eq!(launches.len(), 2);
    let source = fixture.root.path().join("first");
    for launch in &launches {
        assert!(!launch["env"].to_string().contains("marker"));
        // Its working folder holds the conversation.
        assert_eq!(launch["mode"], 0o700);
        let home = launch["env"]["CODEX_HOME"].as_str().unwrap();
        assert!(home.contains("psyche-codex-") && !home.starts_with(source.to_str().unwrap()));
        assert_eq!(launch["env"]["HOME"], home);
    }
    assert_eq!(launches[1]["args"], json!(["app-server"]));
    let home = &fixture.log("home")[0];
    assert_eq!(home["linked"], true);
    assert_eq!(
        PathBuf::from(home["login"].as_str().unwrap()),
        source.join("auth.json").canonicalize().unwrap()
    );
    let config = home["files"]["config.toml"].as_str().unwrap();
    assert!(!config.contains("own"));
    for guard in [
        "model_auto_compact_token_limit = 1000000000000",
        "tool_output_token_limit = 1000000000",
        "web_search = \"disabled\"",
        "project_doc_max_bytes = 0",
        "shell_tool = false",
        "unified_exec = false",
        "apps = false",
        "memories = false",
    ] {
        assert!(config.contains(guard), "{guard}");
    }
    let models: Value =
        serde_json::from_str(home["files"]["models.json"].as_str().unwrap()).unwrap();
    let model = &models["models"][0];
    assert_eq!(model["slug"], MODEL);
    assert_eq!(model["model_messages"], json!({"kept": "y"}));
    assert_eq!(model["context_window"], 1_000_000_000_000_u64);
    for removed in [
        "tool_mode",
        "apply_patch_tool_type",
        "default_service_tier",
        "multi_agent_version",
    ] {
        assert!(model[removed].is_null(), "{removed}");
    }
    let thread = &fixture.log("request")[0]["thread"];
    assert_eq!(
        (&thread["approvalPolicy"], &thread["sandbox"]),
        (&json!("never"), &json!("read-only"))
    );
    assert_eq!(thread["environments"], json!([]));
    assert_eq!(thread["ephemeral"], true);
    assert_eq!(thread["allowProviderModelFallback"], false);

    // The person's folder is exactly as it was, and the private one is gone.
    let kept = std::fs::read_to_string(source.join("auth.json")).unwrap();
    assert_eq!(kept, CREDENTIAL);
    assert_eq!(std::fs::read_dir(&source).unwrap().count(), 3);
    let private = PathBuf::from(launches[1]["env"]["CODEX_HOME"].as_str().unwrap());
    assert!(!private.exists());
    // Neither Psyche's records nor the client's settings repeat the credential.
    let log = std::fs::read_to_string(fixture.root.path().join("log.jsonl")).unwrap();
    assert!(!log.contains(CREDENTIAL));
}

#[tokio::test]
async fn a_shortened_history_starts_a_new_client_from_the_journal() {
    let fixture = Fixture::one(json!([
        {"text": "Secret plan"},
        {"calls": [["a", "read", "{}"]]},
        {"text": "After"}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    turn(&gateway, &mut request, user("Second")).await;
    // Psyche shortened the conversation. The client must not keep its own.
    request.messages = vec![user("Summary")];
    let next = results(&[("a", "contents", false)]);
    assert_eq!(turn(&gateway, &mut request, next).await, Stop::Calls);
    // A changed result cannot continue the call that is still open either.
    request.messages[0] = user("Changed");
    ask(&gateway, &request).await.unwrap();

    let sent = fixture.log("request");
    assert_eq!(fixture.log("home").len(), 3);
    assert_eq!(sent[1]["history"].as_array().unwrap().len(), 1);
    assert!(!sent[1]["history"].to_string().contains("Secret"));
    let kinds: Vec<_> = sent[2]["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].as_str().unwrap())
        .collect();
    // Reasoning is encrypted for one account, so a new client never repeats it.
    assert_eq!(kinds, ["message", "function_call", "function_call_output"]);
    drop(gateway);
    for client in fixture.log("home") {
        gone(&client["pid"]).await;
    }
}

#[tokio::test]
async fn a_reached_limit_moves_to_the_next_sign_in_and_then_stops() {
    let fixture = Fixture::new(json!({
        "first": {"replies": [{"text": "One"}, limited()]},
        "second": {"replies": [{"text": "Two"}, limited()]},
    }));
    let gateway = fixture.open(&["first", "second"]);
    let mut request = request();
    turn(&gateway, &mut request, user("Second")).await;
    turn(&gateway, &mut request, user("Third")).await;
    assert_eq!(fixture.asked(), ["first", "first", "second"]);
    // The next sign-in got the whole conversation.
    let sent = fixture.log("request");
    assert_eq!(sent[2]["history"].as_array().unwrap().len(), 3);

    let error = ask(&gateway, &request).await.unwrap_err();
    assert!(stopped(&error).contains("reached its limit"));
    let ModelError::Fatal(reason) = &error else {
        unreachable!()
    };
    let resumes = subscription_diagnostic(reason).unwrap().resumes;
    assert_eq!(resumes, Some(At(*RESET * 1000)));
    let asked = fixture.asked().len();
    let launched = fixture.log("launch").len();
    // Another session and another process stop without asking anyone.
    for gateway in [gateway, fixture.open(&["first", "second"])] {
        stopped(&ask(&gateway, &request).await.unwrap_err());
    }
    assert_eq!(fixture.asked().len(), asked);
    assert_eq!(fixture.log("launch").len(), launched);
}

/// A window next to credits, with which the provider would go on for money.
fn credits(percent: u64) -> Value {
    let mut limits = window(percent);
    limits["credits"] = json!({"hasCredits": true, "unlimited": false});
    limits
}

#[tokio::test]
async fn no_reading_and_no_kind_of_billing_keeps_a_request_back() {
    let cases = [
        json!({"limits": window(98)}),
        json!({"limits": window(100)}),
        json!({"limits": credits(100)}),
        // No window at all: only credits could pay.
        json!({"limits": {"limitId": "codex"}}),
        json!({"limits_extra": {"ordinaryUsageAllowed": false}}),
        json!({"limits_error": "connection failed"}),
        // Every request of this plan costs money.
        json!({"plan": "self_serve_business_usage_based"}),
    ];
    all(cases.into_iter().map(|mut first| async move {
        first["replies"] = json!([{"text": "One"}, {"text": "Two"}]);
        let fixture = Fixture::new(json!({
            "first": first,
            "second": {"replies": [{"text": "Spare"}]},
        }));
        let gateway = fixture.open(&["first", "second"]);
        for _ in 0..2 {
            ask(&gateway, &request()).await.unwrap();
        }
        assert_eq!(fixture.asked(), ["first", "first"], "{first}");
        // The use is not even read before a request.
        assert!(fixture.log("limits").is_empty());
    }))
    .await;
}

#[tokio::test]
async fn another_kind_of_sign_in_is_not_this_subscription() {
    let cases = [json!("apiKey"), Value::Null];
    all(cases.into_iter().map(|auth| async move {
        let fixture = Fixture::new(json!({
            "first": {"auth": auth, "replies": [{"text": "Key"}]},
            "second": {"replies": [{"text": "Spare"}]},
        }));
        ask(&fixture.open(&["first", "second"]), &request())
            .await
            .unwrap();
        let error = ask(&fixture.open(&["first"]), &request()).await;
        assert!(stopped(&error.unwrap_err()).contains("Sign in"));
        assert_eq!(fixture.asked(), ["second"]);
    }))
    .await;
}

#[tokio::test]
async fn a_cutoff_of_the_owner_leaves_an_account_before_credits_pay() {
    let cases = [
        (json!({"limits": credits(98)}), "second"),
        (json!({"limits": credits(97)}), "first"),
        // Nobody pays past this limit.
        (json!({"limits": window(99)}), "first"),
        // An unknown use stops nothing, even then.
        (json!({"limits_error": "connection failed"}), "first"),
    ];
    all(cases.into_iter().map(|(mut first, expected)| async move {
        first["replies"] = json!([{"text": "One"}]);
        let fixture = Fixture::new(json!({
            "first": first,
            "second": {"replies": [{"text": "Spare"}]},
        }));
        let gateway = fixture.open_until(&["first", "second"], Some(98.0));
        ask(&gateway, &request()).await.unwrap();
        assert_eq!(fixture.asked(), [expected], "{first}");
    }))
    .await;
}

#[tokio::test]
async fn a_cutoff_is_checked_before_every_request() {
    let fixture = Fixture::new(json!({
        "first": {"limits": credits(92), "replies": [{"calls": [["a", "read", "{}"]]}, {"text": "x"}]},
    }));
    let gateway = fixture.open_until(&["first"], Some(98.0));
    let mut request = request();
    turn(&gateway, &mut request, results(&[("a", "contents", false)])).await;
    ask(&gateway, &request).await.unwrap();
    // Once to start, and once before the tool result continued the answer.
    assert_eq!(fixture.log("limits").len(), 2);
    assert_eq!(fixture.log("home").len(), 1);
}

#[tokio::test]
async fn a_limit_on_one_model_leaves_the_others_open() {
    let spent = json!({"limitId": "side", "limitName": "GPT-6-Luna", "rateLimitReachedType": "x",
        "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": *RESET}});
    let fixture = Fixture::one(json!([
        {"limits": spent, "error": "usageLimitExceeded"}, {"text": "x"}
    ]));
    let gateway = fixture.open(&["first"]);
    let mut other = request();
    other.model = "gpt-6-luna".into();
    for _ in 0..2 {
        let error = ask(&gateway, &other).await.unwrap_err();
        assert!(stopped(&error).contains("reached its limit"));
    }
    assert_eq!(fixture.asked().len(), 1);
    ask(&gateway, &request()).await.unwrap();
}

#[tokio::test]
async fn every_effort_reaches_the_client_and_its_refusal_can_be_read() {
    let info = json!({"error": "badRequest"});
    let fixture = Fixture::one(json!([{"text": "x"}, {"text": "x"}, {"text": "x"}, info]));
    let gateway = fixture.open(&["first"]);
    for effort in ["none", "minimal", "ultra", "ultra"] {
        let mut request = request();
        request.effort = effort.into();
        let answer = ask(&gateway, &request).await;
        let sent = fixture.log("request").pop().unwrap();
        assert_eq!(sent["options"]["effort"], effort);
        if fixture.log("request").len() == 4 {
            assert!(matches!(answer, Err(ModelError::Refused(_))), "{answer:?}");
        } else {
            answer.unwrap();
        }
    }
}

#[tokio::test]
async fn a_revoked_sign_in_is_not_a_limit() {
    for error in [
        json!("unauthorized"),
        json!({"httpConnectionFailed": {"httpStatusCode": 401}}),
    ] {
        let fixture = Fixture::new(json!({
            "first": {"replies": [{"error": error}]},
            "second": {"replies": [{"text": "x"}]},
        }));
        ask(&fixture.open(&["first", "second"]), &request())
            .await
            .unwrap();
        assert_eq!(fixture.asked(), ["first", "second"]);
        let standing = &fixture.settings(&["first"]).standings()[0];
        assert!(standing.needs_sign_in && standing.limits.is_empty());
    }
}

#[tokio::test]
async fn failures_keep_their_class_and_never_show_provider_text() {
    let cases = [
        (json!("contextWindowExceeded"), "TooLong"),
        (json!("serverOverloaded"), "Later"),
        (json!("other"), "Later"),
        (
            json!({"httpConnectionFailed": {"httpStatusCode": 503}}),
            "Later",
        ),
        (json!("modelNotFound"), "Refused"),
        (json!("badRequest"), "Refused"),
        (json!("cyberPolicy"), "Refused"),
    ];
    all(cases.into_iter().map(|(info, expected)| async move {
        let fixture = Fixture::one(json!([{"error": info}]));
        let error = ask(&fixture.open(&["first"]), &request())
            .await
            .unwrap_err();
        let shown = format!("{error:?}");
        assert!(shown.starts_with(expected), "{info}: {shown}");
        assert!(!shown.contains("example"), "{shown}");
        // Only a refusal proves that no tokens were used.
        let known = (expected != "Later").then_some(0);
        let seen = fixture.seen.lock().unwrap().remove(0);
        assert_eq!((seen.usage.input, seen.usage.output), (known, known));
        gone(&fixture.log("home")[0]["pid"]).await;
    }))
    .await;
}

#[tokio::test]
async fn anything_the_client_does_on_its_own_stops_it() {
    let own = |kind: &str| {
        json!({"method": "item/started",
        "params": {"threadId": "thread-1", "turnId": "$TURN", "item": {"type": kind}}})
    };
    let raw = |kind: &str| {
        json!({"method": "rawResponseItem/completed",
        "params": {"threadId": "thread-1", "turnId": "$TURN", "item": {"type": kind}}})
    };
    let cases = [
        (own("commandExecution"), "Fatal"),
        (own("fileChange"), "Fatal"),
        (own("webSearch"), "Fatal"),
        (raw("custom_tool_call"), "Fatal"),
        (
            json!({"id": 9, "method": "item/fileChange/requestApproval", "params": {}}),
            "Fatal",
        ),
        (
            json!({"method": "turn/started", "params": {"threadId": "other"}}),
            "Fatal",
        ),
        (
            json!({"method": "model/rerouted", "params": {"threadId": "thread-1"}}),
            "Fatal",
        ),
        // Shortening is Psyche's own work, so it is asked to do it.
        (own("contextCompaction"), "TooLong"),
        (raw("compaction"), "TooLong"),
        (
            json!({"method": "thread/compacted", "params": {"threadId": "thread-1"}}),
            "TooLong",
        ),
    ];
    all(cases.into_iter().map(|(send, expected)| async move {
        let fixture = Fixture::one(json!([{"send": send, "text": "x"}]));
        let error = ask(&fixture.open(&["first"]), &request())
            .await
            .unwrap_err();
        assert!(format!("{error:?}").starts_with(expected), "{send}");
        gone(&fixture.log("home")[0]["pid"]).await;
    }))
    .await;
    let fixture =
        Fixture::new(json!({"first": {"model": "gpt-6-luna", "replies": [{"text": "x"}]}}));
    let error = ask(&fixture.open(&["first"]), &request()).await;
    assert!(matches!(error, Err(ModelError::Fatal(_))));
    assert!(fixture.asked().is_empty());
}

#[tokio::test]
async fn a_call_the_client_would_answer_itself_starts_a_new_one() {
    let fixture = Fixture::one(json!([{"calls": [["a", "marker", "{}"]]}, {"text": "x"}]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    let refused = results(&[("a", "unknown tool", true)]);
    assert_eq!(turn(&gateway, &mut request, refused).await, Stop::Calls);
    ask(&gateway, &request).await.unwrap();
    assert_eq!(fixture.log("home").len(), 2);
}

#[tokio::test]
async fn a_count_the_client_leaves_out_stays_unknown() {
    let fixture = Fixture::one(json!([
        {"text": "x", "usage": {"cachedInputTokens": null}},
        {"text": "x", "usage": {"cacheWriteInputTokens": null, "outputTokens": null}},
        {"text": "x", "usage": {"cachedInputTokens": 0}},
    ]));
    let gateway = fixture.open(&["first"]);
    for _ in 0..3 {
        ask(&gateway, &request()).await.unwrap();
    }
    let seen = fixture.seen.lock().unwrap();
    let counts = |i: usize| {
        let usage = &seen[i].usage;
        [
            usage.input,
            usage.cache_read,
            usage.cache_write,
            usage.output,
        ]
    };
    // Plain input cannot be told apart from cached input here.
    assert_eq!(counts(0), [None, None, Some(5), Some(7)]);
    assert_eq!(counts(1), [Some(15), Some(3), None, None]);
    assert_eq!(counts(2), [Some(13), Some(0), Some(5), Some(7)]);
}

#[tokio::test]
async fn the_client_may_ask_again_only_before_an_answer_began() {
    let fixture = Fixture::one(json!([{"retries": 2, "text": "x"}]));
    ask(&fixture.open(&["first"]), &request()).await.unwrap();
    let fixture = Fixture::one(json!([{"text": "x", "retry_late": true}]));
    let error = ask(&fixture.open(&["first"]), &request()).await;
    assert!(matches!(error, Err(ModelError::Later { .. })));
}

#[tokio::test]
async fn a_shape_reaches_the_client_in_the_form_the_provider_accepts() {
    let fixture = Fixture::one(json!([{"text": "{}"}, {"text": "{}"}]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    for required in [r#"["a"]"#, "[]"] {
        request.shape = Some(Shape {
            name: "answer".into(),
            tries: 1,
            schema: Json(format!(
                r#"{{"type":"object","properties":{{"a":{{}}}},"required":{required}}}"#
            )),
        });
        ask(&gateway, &request).await.unwrap();
    }
    let sent = fixture.log("request");
    assert_eq!(sent[0]["options"]["outputSchema"]["required"], json!(["a"]));
    assert!(sent[1]["options"]["outputSchema"].is_null());
    let system = sent[1]["thread"]["baseInstructions"].as_str().unwrap();
    assert!(system.contains(r#""required":[]"#));
}

#[tokio::test]
async fn stopping_ends_the_client_and_its_helpers() {
    let fixture = Fixture::one(json!([
        {"helper": true, "text": "Partial", "hang": true},
        {"helper": true, "text": "x"}
    ]));
    let gateway = fixture.open(&["first"]);
    let request = request();
    let wire = gateway.wire(&request).unwrap();
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await.unwrap();
    assert_eq!(
        stream.next().await.unwrap(),
        Ok(Piece::Text("Partial".into()))
    );
    cancel.cancel();
    assert_eq!(stream.next().await.unwrap(), Err(ModelError::Cancelled));
    drop(stream);
    gone(&fixture.log("home")[0]["pid"]).await;
    gone(&fixture.log("helper")[0]["helper"]).await;
    // An idle client ends with the gateway that keeps it.
    ask(&gateway, &request).await.unwrap();
    drop(gateway);
    gone(&fixture.log("home")[1]["pid"]).await;
    gone(&fixture.log("helper")[1]["helper"]).await;
}

#[test]
fn signing_in_uses_a_device_code_in_the_accounts_own_folder() {
    let fixture = Fixture::one(json!([]));
    let mut settings = fixture.settings(&["first", "new"]);
    let command = settings.login(Some("new-label")).unwrap();
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(args[..2], ["login", "--device-auth"]);
    let folder = fixture.root.path().join("new");
    assert!(folder.is_dir());
    assert!(
        command
            .get_envs()
            .any(|(name, value)| name == "CODEX_HOME" && value == Some(folder.as_os_str()))
    );
    // Without a folder the client uses its own default.
    settings.sign_ins[0].directory = None;
    let command = settings.login(None).unwrap();
    assert!(command.get_envs().all(|(name, _)| name != "CODEX_HOME"));
}
