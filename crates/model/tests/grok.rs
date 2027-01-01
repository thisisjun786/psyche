// SPDX-License-Identifier: AGPL-3.0-only
//! The official Grok client lane against a scripted client. Nothing here signs
//! in, reads a credential or reaches a provider.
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
    Affinity, At, Block, ConversationItem, Instructions, Json, Lane, Request, Role, Shape, Tool,
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MODEL: &str = "grok-4";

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

fn billing(used: f64, cap: u64) -> Value {
    json!({"config":{"creditUsagePercent":used, "onDemandCap":{"val":cap},
        "prepaidBalance":{"val":0},
        "currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":format!("{}T00:00:00Z", date(*RESET))}}})
}

fn account(replies: Value) -> Value {
    json!({"billing":billing(10.0, 0), "replies":replies})
}

impl Fixture {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        for name in accounts.as_object().unwrap().keys() {
            std::fs::create_dir(root.path().join(name)).unwrap();
            // Psyche must never open this file, only name it.
            let file = root.path().join(name).join("auth.json");
            std::fs::write(&file, "fake").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        std::fs::write(root.path().join("script.json"), accounts.to_string()).unwrap();
        let program = root.path().join("grok");
        let client = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/grok_cli.py");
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
        Self::new(json!({"first": account(replies)}))
    }

    fn settings(&self, accounts: &[&str]) -> Subscription {
        Subscription {
            provider: Provider::Grok,
            sign_ins: accounts
                .iter()
                .map(|name| SignIn {
                    account: (*name).into(),
                    directory: Some(self.root.path().join(name)),
                    managed: false,
                })
                .collect(),
            pin: None,
            order: accounts.iter().map(|name| (*name).into()).collect(),
            program: Some(self.root.path().join("grok")),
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
        std::fs::read_to_string(self.root.path().join("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }

    /// The accounts that received a model request, in order.
    fn asked(&self) -> Vec<String> {
        let launches = self.log("launch");
        launches
            .iter()
            .map(|l| l["account"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn said(role: Role, blocks: Vec<Block>) -> ConversationItem {
    ConversationItem { role, blocks }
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
        tools: vec![],
        messages: vec![said(
            Role::User,
            vec![Block::Text("Private question".into())],
        )],
        shape: None,
    }
}

fn with_tools() -> Request {
    let mut request = request();
    request.tools = vec![Tool {
        name: "read".into(),
        about: "Read a file.".into(),
        schema: Json(r#"{"type":"object","properties":{"z":{},"a":{}}}"#.into()),
    }];
    request
}

async fn ask(gateway: &Gateway, request: &Request) -> Result<Vec<Piece>, ModelError> {
    let wire = gateway.wire(request)?;
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await?;
    let mut pieces = Vec::new();
    while let Some(piece) = stream.next().await {
        pieces.push(piece?);
    }
    Ok(pieces)
}

fn envelope(answer: Value, calls: Value) -> Value {
    json!([{"text":["{\"answer\""], "end":{"structuredOutput":{"answer":answer,"calls":calls}}}])
}

fn stopped(error: ModelError) -> (String, Option<At>) {
    let ModelError::Fatal(reason) = error else {
        panic!("{error:?}");
    };
    let stop = subscription_diagnostic(&reason).unwrap_or_else(|| panic!("{reason}"));
    (stop.text.into(), stop.resumes)
}

#[tokio::test]
async fn a_plain_answer_streams_and_the_conversation_stays_out_of_the_arguments() {
    let fixture = Fixture::one(json!([{"text":["Hel","lo"]}]));
    let mut request = request();
    request.messages[0]
        .blocks
        .push(Block::inline_image("image/png", "YQ=="));
    let pieces = ask(&fixture.open(&["first"]), &request).await.unwrap();
    assert_eq!(pieces[0], Piece::Text("Hel".into()));
    assert_eq!(pieces[1], Piece::Text("lo".into()));
    assert_eq!(pieces[2], Piece::Block(Block::Text("Hello".into())));
    let Piece::Usage(usage) = &pieces[3] else {
        panic!("{pieces:?}");
    };
    assert_eq!(
        (usage.input, usage.cache_read, usage.output),
        (Some(60), Some(40), Some(7))
    );
    assert_eq!(usage.account.as_deref(), Some("first"));
    assert_eq!(pieces[4], Piece::End(Stop::Done));

    let launch = &fixture.log("launch")[0];
    let arguments = launch["args"].to_string();
    for private in ["Private question", "Fixed instructions", "Session note"] {
        assert!(!arguments.contains(private));
        assert!(launch["blocks"][0].to_string().contains(private));
    }
    assert_eq!(
        launch["blocks"][1],
        json!({"type":"image","data":"YQ==","mimeType":"image/png"})
    );
    let args: Vec<_> = launch["args"].as_array().unwrap().iter().collect();
    for (flag, value) in [
        ("--tools", "todo_write"),
        (
            "--disallowed-tools",
            "todo_write,search_tool,use_tool,Agent",
        ),
        ("--output-format", "streaming-json"),
        ("--max-turns", "1"),
        ("--effort", "high"),
        ("--model", MODEL),
    ] {
        let at = args.iter().position(|arg| *arg == flag).unwrap();
        assert_eq!(args[at + 1], value);
    }
    let config = launch["config"].as_str().unwrap();
    assert!(config.contains("max_completion_tokens = 4096"));
    assert!(config.contains("max_retries = 0"));
    // Other users cannot read the conversation while the client runs.
    assert_eq!(launch["mode"], 0o700);
    let measured = fixture.seen.lock().unwrap();
    assert_eq!(measured.len(), 1);
    assert_eq!(measured[0].usage.output, Some(7));
}

/// Keys reach the test from its environment, so run it again with some set.
#[test]
fn no_api_key_or_private_setting_reaches_the_client() {
    const KEYS: [&str; 6] = [
        "XAI_API_KEY",
        "GROK_API_KEY",
        "GROK_CODE_XAI_API_KEY",
        "GROK_OAUTH2_CLIENT_ID",
        "GROK_CLI_CHAT_PROXY_BASE_URL",
        "OPENAI_API_KEY",
    ];
    if std::env::var_os("XAI_API_KEY").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "no_api_key_or_private_setting_reaches_the_client",
            ])
            .envs(KEYS.map(|name| (name, "paid-key-marker")))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let fixture = Fixture::one(json!([{"text":["ok"]}]));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(ask(&fixture.open(&["first"]), &request()))
        .unwrap();
    let login = fixture.settings(&["first"]).login(None).unwrap();
    assert!(
        login
            .get_args()
            .eq(["login", "--device-auth"].map(std::ffi::OsStr::new))
    );
    assert!(login.get_envs().all(|(name, value)| {
        let known = name.to_string_lossy();
        !KEYS.contains(&&*known) && value.is_none_or(|v| v != "paid-key-marker")
    }));
    for launch in fixture.log("agent").iter().chain(&fixture.log("launch")) {
        let env = launch["env"].as_object().unwrap();
        assert!(!launch["env"].to_string().contains("paid-key-marker"));
        assert!(KEYS.iter().all(|key| !env.contains_key(*key)));
        assert_eq!(env["GROK_DISABLE_API_KEY_AUTH"], "1");
        // The person's own configuration can name a paid key.
        let home = env["GROK_HOME"].as_str().unwrap();
        assert!(!home.starts_with(fixture.root.path().to_str().unwrap()));
        assert_eq!(env["HOME"], *home);
    }
}

#[tokio::test]
async fn psyche_receives_calls_and_returns_recorded_results() {
    let calls =
        json!([{"name":"read","arguments":"{ \"z\":1e3 }"},{"name":"read","arguments":"{}"}]);
    let mut replies = envelope(json!("Looking"), calls);
    replies
        .as_array_mut()
        .unwrap()
        .push(json!({"end":{"structuredOutput":{"answer":"Done","calls":[]}}}));
    let fixture = Fixture::one(replies);
    let gateway = fixture.open(&["first"]);
    let mut request = with_tools();
    let pieces = ask(&gateway, &request).await.unwrap();
    let blocks: Vec<_> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Block(block) => Some(block.clone()),
            _ => None,
        })
        .collect();
    let [
        Block::Text(text),
        Block::Call {
            id: one,
            tool,
            args,
            ..
        },
        Block::Call { id: two, .. },
    ] = &blocks[..]
    else {
        panic!("{blocks:?}");
    };
    assert_eq!(
        (text.as_str(), tool.as_str(), args.0.as_str()),
        ("Looking", "read", "{ \"z\":1e3 }")
    );
    assert_ne!(one, two);
    assert_eq!(pieces.last(), Some(&Piece::End(Stop::Calls)));
    // Raw structured output is not answer text.
    assert_eq!(pieces[0], Piece::Text("Looking".into()));

    let result = |id: &str, error| Block::Result {
        id: id.into(),
        text: format!("result of {id}"),
        error,
    };
    let results = vec![result(one, false), result(two, true)];
    request.messages.push(said(Role::Assistant, blocks.clone()));
    request.messages.push(said(Role::User, results));
    let pieces = ask(&gateway, &request).await.unwrap();
    assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
    let launches = fixture.log("launch");
    assert_eq!(
        document(&launches[0])["tools"][0]["name"].as_str(),
        Some("read")
    );
    // The session knows the question, but not the ids that the results name.
    let document = document(&launches[1]);
    assert_eq!(document.as_object().unwrap().len(), 1);
    assert_eq!(
        document["conversation"][0]["content"][1]["call"]["id"],
        **one
    );
    assert_eq!(
        document["conversation"][1]["content"][1]["result"],
        json!({"id":two,"text":format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\nresult of {two}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"),"error":true})
    );
}

fn document(launch: &Value) -> Value {
    serde_json::from_str(launch["blocks"][0]["text"].as_str().unwrap()).unwrap()
}

/// What a flag of this launch was set to.
fn flag(launch: &Value, name: &str) -> Option<String> {
    let args = launch["args"].as_array().unwrap();
    let at = args.iter().position(|arg| arg == name)?;
    Some(args[at + 1].as_str().unwrap().into())
}

/// Ask, then record the answer and the next question.
async fn turn(gateway: &Gateway, request: &mut Request, next: &str) {
    let pieces = ask(gateway, request).await.unwrap();
    let blocks = pieces.into_iter().filter_map(|piece| match piece {
        Piece::Block(block) => Some(block),
        _ => None,
    });
    let answer = said(Role::Assistant, blocks.collect());
    let next = said(Role::User, vec![Block::Text(next.into())]);
    request.messages.extend([answer, next]);
}

#[tokio::test]
async fn a_session_goes_on_with_only_what_is_new() {
    let fixture = Fixture::one(json!([{"text":["One"]},{"text":["Two"]},{"text":["Three"]}]));
    let gateway = fixture.open(&["first"]);
    let mut request = request();
    turn(&gateway, &mut request, "Second question").await;
    turn(&gateway, &mut request, "Third question").await;
    ask(&gateway, &request).await.unwrap();

    let launches = fixture.log("launch");
    assert_eq!(launches.len(), 3);
    let name = flag(&launches[0], "--session-id").unwrap();
    for (launch, question) in [
        (&launches[1], "Second question"),
        (&launches[2], "Third question"),
    ] {
        assert_eq!(flag(launch, "--resume").as_ref(), Some(&name));
        assert_eq!(flag(launch, "--session-id"), None);
        assert_eq!(launch["scratch"], launches[0]["scratch"]);
        assert_eq!(
            document(launch),
            json!({"conversation":[{"role":"user","content":[{"text":question}]}]})
        );
        // The rest of the request has to stay the same for the provider's cache.
        for same in ["--system-prompt-override", "--model", "--effort", "--cwd"] {
            assert_eq!(flag(launch, same), flag(&launches[0], same));
        }
        assert_eq!(launch["config"], launches[0]["config"]);
    }
    let folder = launches[0]["scratch"].as_str().unwrap().to_owned();
    assert!(std::path::Path::new(&folder).exists());
    // The client's copy of the conversation goes with the connection.
    drop(gateway);
    assert!(psys_model::settle(psys_model::SETTLES_WITHIN));
    assert!(!std::path::Path::new(&folder).exists());
}

#[tokio::test]
async fn a_changed_history_or_a_lost_session_starts_over_with_everything() {
    let fixture = Fixture::one(json!([{"text":["One"]},{"text":["Two"]}]));
    let gateway = fixture.open(&["first"]);
    let mut changed = request();
    turn(&gateway, &mut changed, "Second question").await;
    changed.messages[0].blocks = vec![Block::Text("Shortened".into())];
    ask(&gateway, &changed).await.unwrap();
    let launches = fixture.log("launch");
    assert_eq!(flag(&launches[1], "--resume"), None);
    assert_ne!(launches[0]["scratch"], launches[1]["scratch"]);
    let conversation = document(&launches[1])["conversation"].clone();
    assert_eq!(conversation.as_array().unwrap().len(), 3);

    let fixture = Fixture::one(json!([{"text":["One"],"unsaved":true},{"text":["Two"]}]));
    let gateway = fixture.open(&["first"]);
    let mut lost = request();
    turn(&gateway, &mut lost, "Second question").await;
    let refused = ask(&gateway, &lost).await;
    assert!(
        matches!(refused, Err(ModelError::Later { .. })),
        "{refused:?}"
    );
    // The core asks again, and no session stands in the way any more.
    ask(&gateway, &lost).await.unwrap();
    let whole = document(fixture.log("launch").last().unwrap());
    assert_eq!(whole["conversation"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn invalid_calls_release_nothing() {
    for call in [
        json!({"name":"shell","arguments":"{}"}),
        json!({"name":"read","arguments":"{"}),
        json!({"name":"read","arguments":"[]"}),
        json!({"name":"read"}),
    ] {
        let calls = json!([{"name":"read","arguments":"{}"}, call]);
        let fixture = Fixture::one(envelope(json!(""), calls));
        let result = ask(&fixture.open(&["first"]), &with_tools()).await;
        assert!(
            matches!(result, Err(ModelError::MalformedStream(_))),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn a_shaped_answer_keeps_its_schema_with_and_without_tools() {
    let shape = Shape {
        name: "answer".into(),
        schema: Json(r#"{"type":"object","properties":{"n":{"type":"number"}}}"#.into()),
        tries: 1,
    };
    for (tools, output) in [
        (false, json!({"n":2})),
        (true, json!({"answer":{"n":2},"calls":[]})),
    ] {
        let fixture = Fixture::one(json!([{"text":["{"],"end":{"structuredOutput":output}}]));
        let mut request = if tools { with_tools() } else { request() };
        request.shape = Some(shape.clone());
        let pieces = ask(&fixture.open(&["first"]), &request).await.unwrap();
        assert_eq!(pieces[0], Piece::Text(r#"{"n":2}"#.into()));
        let args = fixture.log("launch")[0]["args"].clone();
        let args: Vec<_> = args.as_array().unwrap().clone();
        let at = args.iter().position(|arg| arg == "--json-schema").unwrap();
        assert!(
            args[at + 1]
                .as_str()
                .unwrap()
                .contains(r#""n":{"type":"number"}"#)
        );
    }
}

#[tokio::test]
async fn null_is_an_answer_only_if_the_schema_of_the_caller_allows_it() {
    let empty = json!({"answer":null,"calls":[]});
    for (kind, tools, end, accepted) in [
        (
            r#"["object","null"]"#,
            true,
            json!({"structuredOutput":null}),
            false,
        ),
        (
            r#"["object","null"]"#,
            true,
            json!({"structuredOutput":{"calls":[]}}),
            false,
        ),
        (
            r#"["object","null"]"#,
            true,
            json!({"structuredOutput":empty.clone()}),
            true,
        ),
        (
            r#"["object","null"]"#,
            false,
            json!({"structuredOutput":null}),
            true,
        ),
        (r#"["object","null"]"#, false, json!({}), false),
        (
            r#""object""#,
            true,
            json!({"structuredOutput":empty.clone()}),
            false,
        ),
        (
            r#""object""#,
            false,
            json!({"structuredOutput":null}),
            false,
        ),
    ] {
        let fixture = Fixture::one(json!([{"end":end}]));
        let mut request = if tools { with_tools() } else { request() };
        request.shape = Some(Shape {
            name: "answer".into(),
            schema: Json(format!(r#"{{"type":{kind}}}"#)),
            tries: 1,
        });
        let result = ask(&fixture.open(&["first"]), &request).await;
        assert_eq!(result.is_ok(), accepted, "{kind} {tools} {end}");
        if let Ok(pieces) = result {
            assert_eq!(pieces[0], Piece::Text("null".into()));
        }
    }
}

#[tokio::test]
async fn a_client_that_brings_its_own_tools_is_stopped() {
    for reply in [
        json!({"tools":["run_terminal_command"],"text":["no"]}),
        json!({"events":[{"type":"tool_call","toolName":"read_file"}]}),
        json!({"ready":false,"text":["no"]}),
    ] {
        let fixture = Fixture::one(json!([reply]));
        let error = ask(&fixture.open(&["first"]), &request())
            .await
            .unwrap_err();
        assert!(stopped(error).0.contains("does not manage"));
    }
}

fn alive(pid: &Value) -> bool {
    // A zombie still answers `kill -0`, so an unreaped child also counts.
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test]
async fn cancelling_returns_at_once_and_leaves_no_process_or_file() {
    let fixture = Fixture::one(json!([{"text":["partial"],"hang":true}]));
    let gateway = fixture.open(&["first"]);
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await.unwrap();
    assert_eq!(stream.next().await, Some(Ok(Piece::Text("partial".into()))));
    let deadline = Instant::now() + Duration::from_secs(10);
    while fixture.log("hanging").is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let scratch = fixture.log("launch")[0]["scratch"].clone();
    let prompt = std::path::Path::new(scratch.as_str().unwrap()).join("prompt.json");
    assert!(!prompt.exists());
    let pids = fixture.log("hanging")[0]["pids"]
        .as_array()
        .unwrap()
        .clone();
    assert!(pids.iter().all(alive));
    let start = Instant::now();
    cancel.cancel();
    assert_eq!(stream.next().await, Some(Err(ModelError::Cancelled)));
    assert!(start.elapsed() < Duration::from_millis(150));
    let left =
        || pids.iter().any(alive) || std::path::Path::new(scratch.as_str().unwrap()).exists();
    let deadline = Instant::now() + Duration::from_secs(10);
    while left() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!left());
    // The client had time to finish saving its own sign-in.
    assert_eq!(fixture.log("saved").len(), 1);
}

#[tokio::test]
async fn a_spent_account_hands_over_and_the_last_one_stops_with_its_reset() {
    let spent = json!([{"error":"Internal error: {\"message\":\"API error (status 402 Payment Required): personal-team-blocked:spending-limit: marker\",\"http_status\":402}"}]);
    let fixture = Fixture::new(json!({
        "first": account(spent.clone()),
        "second": account(json!([{"text":["ok"]},spent[0]])),
    }));
    let accounts = ["first", "second"];
    let gateway = fixture.open(&accounts);
    let pieces = ask(&gateway, &request()).await.unwrap();
    assert_eq!(pieces[0], Piece::Text("ok".into()));
    assert_eq!(fixture.asked(), ["first", "second"]);
    // The limit is known to later processes, and the reset comes from billing.
    let error = ask(&fixture.open(&accounts), &request()).await.unwrap_err();
    let (text, resumes) = stopped(error);
    assert!(text.contains("reached its limit"));
    assert_eq!(resumes, Some(At(*RESET * 1000)));
    assert_eq!(fixture.asked(), ["first", "second", "second"]);
    ask(&gateway, &request()).await.unwrap_err();
    assert_eq!(fixture.asked().len(), 3);
}

#[tokio::test]
async fn no_billing_reply_keeps_a_request_back() {
    // Used up, open to charges, prepaid and unknown. The flag tells whether
    // the request still goes out under an owner's cutoff at 98 percent.
    let mut prepaid = billing(99.0, 0);
    prepaid["config"]["prepaidBalance"] = json!({"val": 100});
    for (reply, guarded) in [
        (billing(98.0, 0), true),
        (billing(100.0, 0), true),
        (billing(1.0, 500), true),
        (billing(100.0, 500), false),
        (prepaid, false),
        (json!({}), true),
        (json!({"config":{"creditUsagePercent":1}}), true),
    ] {
        let fixture = Fixture::new(json!({
            "first": {"billing":reply, "replies":[{"text":["ok"]},{"text":["ok"]}]}
        }));
        ask(&fixture.open(&["first"]), &request()).await.unwrap();
        // The use is not even read before a request.
        assert!(fixture.log("billing").is_empty());
        let result = ask(&fixture.open_until(&["first"], Some(98.0)), &request()).await;
        assert_eq!(result.is_ok(), guarded, "{reply}");
        assert_eq!(fixture.asked().len(), 1 + usize::from(guarded), "{reply}");
        if let Err(error) = result {
            stopped(error);
            assert_eq!(fixture.seen.lock().unwrap()[1].usage.input, Some(0));
        }
    }
}

#[tokio::test]
async fn a_cutoff_reads_the_use_before_every_request() {
    let fixture = Fixture::one(json!([{"text":["a"]},{"text":["b"]}]));
    let gateway = fixture.open_until(&["first"], Some(98.0));
    ask(&gateway, &request()).await.unwrap();
    ask(&gateway, &request()).await.unwrap();
    assert_eq!(fixture.log("billing").len(), 2);
    // The agent mode is asked for usage only. It never opens a session.
    let methods: Vec<_> = fixture
        .log("request")
        .iter()
        .map(|r| r["method"].clone())
        .collect();
    let once = ["initialize", "authenticate"];
    assert_eq!(methods, [once, once].concat());
    assert_eq!(
        fixture.log("request")[1]["params"]["methodId"],
        "cached_token"
    );
}

#[tokio::test]
async fn every_effort_reaches_the_client_as_it_was_chosen() {
    let fixture = Fixture::one(json!(vec![json!({"text":["ok"]}); 4]));
    let gateway = fixture.open(&["first"]);
    for effort in ["", "none", "minimal", "ultra"] {
        let mut request = request();
        request.effort = effort.into();
        ask(&gateway, &request).await.unwrap();
        let launch = fixture.log("launch").pop().unwrap();
        let args: Vec<_> = launch["args"].as_array().unwrap().iter().collect();
        let at = args.iter().position(|arg| *arg == "--effort");
        let sent = at.and_then(|at| args[at + 1].as_str());
        assert_eq!(sent, (!effort.is_empty()).then_some(effort));
    }
}

#[tokio::test]
async fn a_failed_sign_in_is_not_a_limit() {
    let ok = json!([{"text":["ok"]}]);
    let refused = json!([{"error":"Internal error: {\"message\":\"Unauthorized (401)\",\"http_status\":401}"}]);
    for cutoff in [None, Some(98.0)] {
        let fixture = Fixture::new(json!({
            "missing": account(ok.clone()),
            "revoked": {"signed_out":true, "billing":billing(1.0, 0), "replies":refused},
            "refused": account(refused.clone()),
            "good": account(ok.clone()),
        }));
        std::fs::remove_file(fixture.root.path().join("missing/auth.json")).unwrap();
        let accounts = ["missing", "revoked", "refused", "good"];
        let gateway = fixture.open_until(&accounts, cutoff);
        let pieces = ask(&gateway, &request()).await.unwrap();
        assert_eq!(pieces[0], Piece::Text("ok".into()));
        // Reading the use already shows that an account is signed out.
        let expected = ["revoked", "refused", "good"];
        assert_eq!(fixture.asked(), expected[usize::from(cutoff.is_some())..]);
        let standings = fixture.settings(&accounts).standings();
        let signed_out: Vec<_> = standings.iter().map(|s| s.needs_sign_in).collect();
        assert_eq!(signed_out, [true, true, true, false]);
        assert!(standings.iter().all(|s| s.limits.is_empty()));
        let error = ask(&fixture.open(&["missing"]), &request())
            .await
            .unwrap_err();
        assert!(stopped(error).0.contains("Sign in"));
    }
}

#[tokio::test]
async fn other_failures_keep_their_meaning_and_hide_the_reply() {
    for (reply, expected) in [
        (
            json!({"error":"x: limited marker"}),
            ModelError::Later { after_ms: None },
        ),
        (json!({"eof":true}), ModelError::Later { after_ms: None }),
        (
            json!({"events":[{"type":"auto_compact_started"}]}),
            ModelError::TooLong,
        ),
        (
            json!({"error":"Internal error: {\"message\":\"maximum context length marker\",\"http_status\":400}"}),
            ModelError::TooLong,
        ),
        (
            json!({"end":{"modelUsage":{"grok-4-fast":{}}}}),
            ModelError::Fatal("Rhea received a different model".into()),
        ),
    ] {
        let fixture = Fixture::one(json!([reply]));
        let error = ask(&fixture.open(&["first"]), &request())
            .await
            .unwrap_err();
        assert_eq!(error, expected, "{reply}");
    }
    let mut budget = request();
    budget.effort = String::new();
    budget.thinking = Some(Json(r#"{"type":"enabled","budget_tokens":2000}"#.into()));
    let fixture = Fixture::one(json!([]));
    let error = ask(&fixture.open(&["first"]), &budget).await.unwrap_err();
    assert!(
        matches!(&error, ModelError::Refused(why) if why.contains("only thinking effort levels"))
    );
    assert!(fixture.asked().is_empty());
}
