// SPDX-License-Identifier: AGPL-3.0-only
//! One session across every provider this computer is signed in to: what a
//! plain start finds, and how a conversation moves between them. The official
//! clients are scripted, so no account, credential or provider is involved.
#![cfg(unix)]
#[allow(dead_code)]
mod support;

#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;

use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use support::Gateway;

const OPAQUE: &str = "bound-to-the-first-provider";

fn said(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop":"end_turn"})
}

/// An answer of the first provider, with reasoning only that provider can read.
fn response(text: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":OPAQUE},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    format!("data: {event}\n\n")
}

/// A home that is signed in to Claude, ChatGPT and Antigravity.
struct Home {
    root: tempfile::TempDir,
}

impl Home {
    fn new(claude: Value, antigravity: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = Self { root };
        for folder in ["work", "claude", "agy", ".codex", ".gemini/antigravity-cli"] {
            fs::create_dir_all(home.path(folder)).unwrap();
        }
        let write = |name: &str, value: Value| {
            fs::write(home.path(name), value.to_string()).unwrap();
        };
        write(".claude.json", json!({"oauthAccount":{}}));
        write(
            ".codex/auth.json",
            json!({"auth_mode":"chatgpt","tokens":{"access_token":"fixture","account_id":"b"}}),
        );
        write(".gemini/antigravity-cli/antigravity-oauth-token", json!({}));
        let default = |replies| json!({"default":{"replies":replies}});
        write("claude/script.json", json!({"accounts":default(claude)}));
        write("agy/script.json", default(antigravity));
        for name in ["claude", "agy"] {
            let fixture = format!(
                "{}/../../crates/model/tests/fixtures/{name}_cli.py",
                env!("CARGO_MANIFEST_DIR")
            );
            let folder = home.path(name);
            let program = folder.join("client");
            let text = format!(
                "#!/bin/sh\nexec python3 -I '{fixture}' '{}' \"$@\"\n",
                folder.display()
            );
            fs::write(&program, text).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn command(&self) -> Command {
        let mut command = support::binary();
        command
            .current_dir(self.path("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("HOME", self.root.path())
            .env("PSYCHE_HOME", self.path("psyche"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_CLAUDE_CLI", self.path("claude/client"))
            .env("PSYCHE_ANTIGRAVITY_BIN", self.path("agy/client"));
        command
    }

    fn open(&self, model: &str, gateway: Option<&Gateway>) -> (Rpc, Value) {
        self.open_with(model, gateway, &[])
    }

    fn open_with(
        &self,
        model: &str,
        gateway: Option<&Gateway>,
        settings: &[(&str, &str)],
    ) -> (Rpc, Value) {
        let mut command = self.command();
        if let Some(gateway) = gateway {
            command
                .env("PSYCHE_FORMAT", "openai-responses")
                .env("ICARUS_BASE_URL", gateway.base_url())
                .env("ICARUS_API_KEY", "fixture-only");
        }
        command
            .envs(settings.iter().copied())
            .args(["rpc", "--session", "talk", "--model", model]);
        let rpc = Rpc::spawn(&mut command);
        let ready = rpc.until("ready");
        (rpc, ready)
    }

    /// What the client of this provider would have sent.
    fn requests(&self, name: &str) -> Vec<Value> {
        let log = fs::read_to_string(self.path(name).join("log.jsonl"));
        log.unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == "request")
            .collect()
    }
}

/// Core refuses an ID it has seen.
fn fresh() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn change(rpc: &mut Rpc, model: &str, provider: Option<&str>) -> Value {
    let mut request = json!({"type":"change_model","id":fresh(),"model":model});
    if let Some(provider) = provider {
        request["provider"] = provider.into();
    }
    rpc.send(request);
    rpc.until("model_changed")
}

fn turn(rpc: &mut Rpc, text: &str) -> Value {
    rpc.send(json!({"type":"prompt","id":fresh(),"text":text}));
    rpc.until("accepted");
    rpc.until("done")
}

fn models(rpc: &mut Rpc) -> Vec<Value> {
    rpc.send(json!({"type":"models","id":fresh()}));
    rpc.until("models")["routes"].as_array().unwrap().clone()
}

#[test]
fn every_signed_in_provider_is_found_without_a_gateway_setting() {
    let home = Home::new(json!([]), json!([]));
    let output = home.command().arg("accounts").output().unwrap();
    let shown = String::from_utf8(output.stdout).unwrap();
    for provider in ["claude", "chatgpt", "antigravity"] {
        let row = shown.lines().find(|line| line.starts_with(provider));
        let row = row.unwrap_or_else(|| panic!("no {provider} in {shown}"));
        assert!(row.contains("ready"), "{row}");
        // A new conversation starts on Antigravity without any setting.
        assert_eq!(row.contains("; active"), provider == "antigravity", "{row}");
    }

    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    let routes = models(&mut rpc);
    let found: Vec<_> = routes
        .iter()
        .map(|r| r["provider"].as_str().unwrap())
        .collect();
    // The name of the model chose Claude, so that leads.
    assert_eq!(found, ["claude", "chatgpt", "antigravity"]);
    for (at, route) in routes.iter().enumerate() {
        assert_eq!(route["active"], at == 0, "{route}");
        // `ready` goes without saying.
        assert!(route["state"].is_null(), "{route}");
        assert!(!route["models"].as_array().unwrap().is_empty(), "{route}");
        assert!(route["setting"].is_null(), "{route}");
    }
    // Looking asked no provider anything.
    assert!(home.requests("claude").is_empty() && home.requests("agy").is_empty());
    rpc.finish(0);
}

#[test]
fn a_new_conversation_starts_on_neon_at_high_effort() {
    let home = Home::new(json!([]), json!([{"text":["Neon here."]}]));
    let mut command = home.command();
    let output = command.args(["run", "Who answers?"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let asked = home.requests("agy");
    assert_eq!(asked.len(), 1);
    let sent = asked[0].to_string();
    assert!(
        sent.contains("gemini-4-neon") && sent.contains("high"),
        "{sent}"
    );
    assert!(home.requests("claude").is_empty());
}

#[test]
fn a_client_without_a_sign_in_is_neither_ready_nor_chosen() {
    let home = Home::new(json!([]), json!([]));
    fs::remove_file(home.path(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap();
    let output = home.command().arg("accounts").output().unwrap();
    let shown = String::from_utf8(output.stdout).unwrap();
    let row = |name: &str| shown.lines().find(|line| line.starts_with(name));
    // The list names it only if somebody looks for it.
    if let Some(row) = row("antigravity") {
        assert!(!row.contains("ready") && !row.contains("active"), "{row}");
    }
    assert!(row("chatgpt").unwrap().contains("; active"), "{shown}");
    let asked = home.command().args(["accounts", "antigravity"]).output();
    let asked = String::from_utf8(asked.unwrap().stdout).unwrap();
    assert!(!asked.contains("ready"), "{asked}");
}

#[test]
fn a_conversation_moves_to_a_model_of_the_pass_and_back() {
    use psys_mock_gateway::{MockGateway, Reply};
    let home = Home::new(json!([said("Claude heard you.")]), json!([]));
    let pass = MockGateway::answering(|request| {
        let event = json!({"model":request.body["model"],"choices":[{"index":0,
            "delta":{"content":"The word is plum."},"finish_reason":"stop"}]});
        Reply::Raw(format!("data: {event}\n\ndata: [DONE]\n\n"))
    });
    let url = pass.base_url();
    let settings = [
        ("STENCIL_API_KEY", "pass-secret"),
        ("STENCIL_CLOUD_URL", url.as_str()),
    ];
    let (mut rpc, _) = home.open_with("claude-opus-5-6", None, &settings);
    let routes = models(&mut rpc);
    let route = routes.iter().find(|route| route["provider"] == "omp-pass");
    let listed = route.unwrap()["models"].to_string();
    for model in psys_model::stencil::CHAT_MODELS {
        assert!(listed.contains(model), "{listed}");
    }
    let moved = change(&mut rpc, "glm-5.4", None);
    assert_eq!(
        (&moved["model"], &moved["provider"]),
        (&json!("zai/glm-5.4"), &json!("omp-pass"))
    );
    turn(&mut rpc, "Remember the word plum.");
    // The judge of the pass reads the message beside the writing model.
    let requests = pass.requests();
    let wrote = (requests.iter()).find(|request| request.body["messages"].is_array());
    assert_eq!(wrote.unwrap().body["model"], "zai/glm-5.4");
    change(&mut rpc, "claude-opus-5-6", None);
    turn(&mut rpc, "What was the word?");
    let asked = home.requests("claude");
    assert!(
        asked[0]["messages"]
            .to_string()
            .contains("The word is plum.")
    );
    rpc.finish(0);
}

#[test]
fn a_conversation_moves_to_another_provider_and_back_without_opaque_reasoning() {
    let home = Home::new(json!([said("Claude heard you.")]), json!([]));
    let gateway = Gateway::new(vec![response("The word is plum."), response("Back again.")]);
    let (mut rpc, _) = home.open("fixture", Some(&gateway));
    turn(&mut rpc, "Remember the word plum.");

    let moved = change(&mut rpc, "claude-opus-5-6", Some("claude"));
    assert_eq!(
        (&moved["model"], &moved["provider"]),
        (&json!("claude-opus-5-6"), &json!("claude"))
    );
    rpc.send(json!({"type":"status","id":fresh()}));
    let status = rpc.until("status");
    assert_eq!(
        (&status["model"], &status["provider"]),
        (&moved["model"], &moved["provider"])
    );
    turn(&mut rpc, "What was the word?");
    let asked = home.requests("claude");
    assert_eq!(asked.len(), 1);
    let sent = asked[0]["messages"].to_string();
    for part in [
        "Remember the word plum.",
        "The word is plum.",
        "What was the word?",
    ] {
        assert!(sent.contains(part), "{part} is missing in {sent}");
    }
    assert!(!asked[0].to_string().contains(OPAQUE));

    change(&mut rpc, "gateway:fixture", None);
    turn(&mut rpc, "And now?");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].to_string().contains("Claude heard you."));
    rpc.finish(0);
}

#[test]
fn a_model_name_alone_moves_an_empty_conversation_and_a_reopened_one_stays() {
    let home = Home::new(
        json!([said("Claude again.")]),
        json!([{"text":["Antigravity here."]}]),
    );
    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    let moved = change(&mut rpc, "gemini-4-neon", None);
    assert_eq!(moved["provider"], "antigravity");
    turn(&mut rpc, "Who answers?");
    assert_eq!(home.requests("agy").len(), 1);
    assert!(home.requests("claude").is_empty());
    rpc.finish(0);

    let mut command = home.command();
    command.args(["rpc", "--session", "talk"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.send(json!({"type":"status","id":fresh()}));
    let status = rpc.until("status");
    assert_eq!(status["model"], "gemini-4-neon");
    assert_eq!(status["provider"], "antigravity");
    assert_eq!(change(&mut rpc, "opus", None)["provider"], "claude");
    turn(&mut rpc, "And you?");
    let asked = home.requests("claude");
    assert!(
        asked[0]["messages"]
            .to_string()
            .contains("Antigravity here.")
    );
    rpc.finish(0);
}

#[test]
fn a_chosen_gateway_keeps_the_session_and_only_names_the_others() {
    let home = Home::new(json!([said("Still Claude.")]), json!([]));
    let pin = [("PSYCHE_GATEWAY", "claude-subscription")];
    let (mut rpc, _) = home.open_with("claude-opus-5-6", None, &pin);
    let routes = models(&mut rpc);
    assert_eq!(routes[0]["provider"], "claude");
    assert!(routes.len() > 1);
    for other in &routes[1..] {
        assert!(
            other["models"].as_array().is_none_or(Vec::is_empty),
            "{other}"
        );
        assert!(
            other["setting"]
                .as_str()
                .unwrap()
                .starts_with("PSYCHE_GATEWAY=")
        );
    }
    rpc.send(json!({"type":"change_model","id":fresh(),"model":"gemini-4-neon","provider":"antigravity"}));
    let refused = rpc.until("error");
    assert!(refused.to_string().contains("PSYCHE_GATEWAY"), "{refused}");
    turn(&mut rpc, "Are you there?");
    assert_eq!(home.requests("claude").len(), 1);
    rpc.finish(0);
}

#[test]
fn a_provider_nobody_signed_in_to_is_refused_and_changes_nothing() {
    let home = Home::new(json!([said("Still here.")]), json!([]));
    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    rpc.send(json!({"type":"change_model","id":fresh(),"model":"grok-5"}));
    let refused = rpc.until("error");
    assert!(refused.to_string().contains("not signed in"), "{refused}");
    turn(&mut rpc, "Are you there?");
    assert_eq!(home.requests("claude").len(), 1);
    rpc.finish(0);
}

#[test]
fn an_antigravity_account_that_a_setting_names_is_found_without_its_token_file() {
    let home = Home::new(json!([]), json!([]));
    fs::remove_file(home.path(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap();
    let found = |settings: &[(&str, &str)]| {
        let (mut rpc, _) = home.open_with("claude-opus-5-6", None, settings);
        let routes = models(&mut rpc);
        rpc.finish(0);
        routes.iter().any(|r| r["provider"] == "antigravity")
    };
    assert!(!found(&[]));
    let named = r#"{"antigravity":[{"account":"work"}]}"#;
    assert!(found(&[("PSYCHE_SUBSCRIPTIONS", named)]));
}

/// A gateway whose conversation starts one agent in the background. It holds
/// each request of the agent until the flag is set.
struct Agency {
    url: String,
    /// Requests of the agent.
    asked: Arc<AtomicU64>,
    go: Arc<AtomicBool>,
}

impl Agency {
    fn new() -> Self {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let one = Self {
            url: format!("http://{}/v1", server.local_addr().unwrap()),
            asked: Arc::default(),
            go: Arc::default(),
        };
        let (asked, go) = (one.asked.clone(), one.go.clone());
        let turns = Arc::new(AtomicU64::new(0));
        std::thread::spawn(move || {
            for stream in server.incoming().map_while(Result::ok) {
                let (asked, go, turns) = (asked.clone(), go.clone(), turns.clone());
                std::thread::spawn(move || {
                    let mut input = BufReader::new(&stream);
                    let mut length = 0;
                    for line in input.by_ref().lines().map_while(Result::ok) {
                        if line.is_empty() {
                            break;
                        }
                        let (name, value) = line.split_once(':').unwrap_or_default();
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    input.read_exact(&mut body).unwrap();
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    // An agent has no agents of its own.
                    let reply = if !request["tools"].to_string().contains(DELEGATE) {
                        asked.fetch_add(1, Ordering::SeqCst);
                        while !go.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        response("Seven jars.")
                    } else if turns.fetch_add(1, Ordering::SeqCst) == 0 {
                        let args = json!({"name":"counter","task":"Count the jars.",
                            "background":true});
                        let call = json!({"type":"function_call","call_id":"c1",
                            "name":"delegate","arguments":args.to_string()});
                        let event = json!({"type":"response.completed",
                            "response":{"output":[call]}});
                        format!("data: {event}\n\n")
                    } else {
                        response("The agent is counting.")
                    };
                    // A client that is gone does not matter here.
                    let _ = write!(
                        &stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                        reply.len()
                    );
                });
            }
        });
        one
    }

    fn settings(&self) -> [(&str, &str); 5] {
        [
            ("PSYCHE_APPROVALS", "workspace"),
            ("PSYCHE_PRESET", "coding"),
            ("PSYCHE_FORMAT", "openai-responses"),
            ("ICARUS_BASE_URL", &self.url),
            ("ICARUS_API_KEY", "fixture-only"),
        ]
    }

    /// Wait for a new request of the agent.
    fn held(&self, before: u64) {
        let started = Instant::now();
        while self.asked.load(Ordering::SeqCst) <= before {
            assert!(started.elapsed() < Duration::from_secs(15), "no request");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

const DELEGATE: &str = r#""delegate""#;

#[test]
fn a_working_agent_holds_the_provider_and_continues_on_it_after_a_restart() {
    let home = Home::new(json!([said("Noted.")]), json!([]));
    let agency = Agency::new();
    let (mut rpc, _) = home.open_with("claude-opus-5-6", None, &agency.settings());
    rpc.send(json!({"type":"prompt","id":fresh(),"text":"Have the jars counted."}));
    rpc.until("accepted");
    agency.held(0);
    // The conversation cannot leave while an agent works in the background.
    rpc.send(
        json!({"type":"change_model","id":fresh(),"model":"claude-opus-5-6",
        "provider":"claude"}),
    );
    let refused = rpc.until("error");
    assert_eq!(refused["cause"], "A run is in progress.", "{refused}");
    // A stopped program leaves the agent's request open.
    drop(rpc);
    let mut command = home.command();
    command
        .envs(agency.settings())
        .args(["rpc", "--session", "talk"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.until("status");
    agency.held(1);
    agency.go.store(true, Ordering::SeqCst);
    let ended = rpc.until("child_ended");
    assert_eq!(ended["outcome"], "done", "{ended}");
    rpc.until("done");
    assert!(home.requests("claude").is_empty());
    // Now it can.
    let moved = change(&mut rpc, "claude-opus-5-6", Some("claude"));
    assert_eq!(moved["provider"], "claude");
    turn(&mut rpc, "How many?");
    let sent = home.requests("claude")[0]["messages"].to_string();
    assert!(sent.contains("Seven jars."), "{sent}");
    rpc.finish(0);
}

/// A gateway that only answers `GET /v1/models`.
fn listing() -> String {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming().map_while(Result::ok) {
            let input = BufReader::new(&stream);
            let _ = input
                .lines()
                .find(|line| !matches!(line, Ok(l) if !l.is_empty()));
            let body = json!({"data":[{"id":"plum-1"}]}).to_string();
            let _ = write!(
                &stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn a_reopened_conversation_still_lists_the_gateway_it_left() {
    let home = Home::new(json!([said("Hello.")]), json!([]));
    let url = listing();
    let settings = [
        ("PSYCHE_FORMAT", "openai-responses"),
        ("ICARUS_BASE_URL", url.as_str()),
        ("ICARUS_API_KEY", "fixture-only"),
    ];
    let (mut rpc, _) = home.open_with("plum-1", None, &settings);
    change(&mut rpc, "claude-opus-5-6", Some("claude"));
    turn(&mut rpc, "Hello?");
    rpc.finish(0);
    // No setting names a model for the gateway now.
    let mut command = home.command();
    command.envs(settings).args(["rpc", "--session", "talk"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    let routes = models(&mut rpc);
    assert_eq!(routes[0]["provider"], "claude");
    let gateway = routes.iter().find(|r| r["provider"] == "gateway").unwrap();
    assert_eq!(gateway["models"][0]["id"], "plum-1", "{gateway}");
    rpc.finish(0);
}

/// What the key files of this home and its sign-in alone lead to. A first
/// conversation leaves something to remember. The second draws the memory, and
/// with CoralBricks also sends a scout. Returns the requests of the client, CoralBricks and the pass.
fn from_files_alone(bricks: bool) -> (Vec<Value>, [Vec<psys_mock_gateway::Request>; 2]) {
    use psys_mock_gateway::{MockGateway, Reply};
    let scout = json!({"name":"finder","role":"scout","task":"Find the orchard."});
    let calls = json!([["mcp_psyche_delegate", scout.to_string()]]);
    let claims = json!({"text":[r#"{"claims":[]}"#]});
    let mut replies = vec![claims; 40];
    // Without CoralBricks the client also gets the background work, in any order.
    if bricks {
        replies[1] = json!({ "calls": calls });
    }
    let home = Home::new(json!([]), replies.into());
    let server = || {
        MockGateway::answering(|request| {
            let event = json!({"model":request.body["model"],"choices":[{"index":0,
                "delta":{"content":r#"{"claims":[]}"#},"finish_reason":"stop"}]});
            Reply::Raw(format!("data: {event}\n\ndata: [DONE]\n\n"))
        })
    };
    let (coral, pass, search) = (server(), server(), server());
    fs::create_dir_all(home.path(".config/psyche")).unwrap();
    let keys = ["coralbricks", "omp-pass", "opengateway"];
    for name in keys.iter().skip(usize::from(!bricks)) {
        let file = home.path(&format!(".config/psyche/{name}.key"));
        fs::write(&file, format!("{name}-secret")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    for (session, engines, text) in [
        ("seed", "none", "My orchard is in Bristol."),
        ("next", "moirai", "Where is the orchard?"),
    ] {
        // The addresses lead to the local servers. Nothing else is set.
        let output = home
            .command()
            .env("CORALBRICKS_BASE_URL", coral.base_url())
            .env("STENCIL_CLOUD_URL", pass.base_url())
            .env("OPENGATEWAY_BASE_URL", search.base_url())
            .args(["run", "--session", session, "--engines", engines])
            .args(["--allow", "all", "--wait-engines", text])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(!log.contains("-secret"), "{log}");
        assert!(!log.contains("model unavailable"), "{log}");
    }
    assert!(!search.embedding_requests().is_empty());
    assert!(home.requests("claude").is_empty());
    (home.requests("agy"), [coral.requests(), pass.requests()])
}

#[test]
fn key_files_and_a_sign_in_place_every_model_without_a_setting() {
    for bricks in [true, false] {
        let (asked, [coral, pass]) = from_files_alone(bricks);
        let of = |model: &str| -> Vec<_> {
            let options = asked.iter().map(|sent| &sent["options"]);
            options.filter(|sent| sent["model"] == model).collect()
        };
        let (chat, light) = (of("gemini-4-neon"), of("gemini-4-hydrogen"));
        assert_eq!(chat.len() + light.len(), asked.len());
        assert!(chat.len() >= 2);
        assert!(chat.iter().all(|sent| sent["thought_level"] == "high"));
        // Background work goes to CoralBricks, or else to a light model of the
        // subscription, which cannot turn thinking off for extraction.
        assert_eq!((coral.is_empty(), light.is_empty()), (!bricks, bricks));
        assert!(light.iter().all(|sent| sent["thought_level"] == "low"));
        for request in &coral {
            assert_eq!(request.body["model"], "deepseek-v4.1-flash-value");
        }
        let scouts = pass.iter().filter(|request| {
            request.body["model"] == "deepseek/deepseek-v4.1-flash"
                && request.body["reasoning_effort"] == "high"
        });
        assert_eq!(scouts.count(), usize::from(bricks), "{pass:?}");
    }
}
