// SPDX-License-Identifier: AGPL-3.0-only
//! Real connections to a tool server on this computer, over pipes and over
//! loopback HTTP. Nothing leaves the computer.
use psys_tools::mcp::{CALL, FIND, Flight, Link, Server, Servers};
use psys_types::{ActResult, structured};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp_server.py");
const DEPTH: &str = "The water at north is 12 feet deep.";
// The digest stands in for the dot that no provider takes.
const TIDE: &str = "pier__tide_lookup_";

struct Scene {
    dir: tempfile::TempDir,
    remote: Option<Child>,
}

impl Scene {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            remote: None,
        }
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("log")
    }

    fn messages(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.log()).unwrap_or_default();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        lines.collect()
    }

    fn count(&self, method: &str) -> usize {
        let all = self.messages();
        all.iter().filter(|m| m["method"] == method).count()
    }

    fn number(&self, field: &str) -> Option<u64> {
        self.messages().iter().rev().find_map(|m| m[field].as_u64())
    }

    fn stdio(&self) -> Link {
        Link::Stdio {
            command: "python3".into(),
            args: vec![FIXTURE.into(), self.log().display().to_string()],
            env: vec!["CARGO_MANIFEST_DIR".into(), "NOT_SET_ANYWHERE".into()],
        }
    }

    fn http(&mut self, options: &[&str], token: Option<&str>) -> Link {
        let mut command = Command::new("python3");
        command.arg(FIXTURE).arg(self.log()).arg("--http");
        command.args(options);
        if let Some(token) = token {
            command.env("FIXTURE_TOKEN", token);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        let output = child.stdout.take().unwrap();
        BufReader::new(output).read_line(&mut port).unwrap();
        self.remote = Some(child);
        Link::Http {
            url: format!("http://127.0.0.1:{}/mcp", port.trim()),
            token_env: token.map(|_| "CARGO_PKG_NAME".into()),
        }
    }

    fn servers(&self, server: Server) -> Arc<Servers> {
        Arc::new(Servers::new(vec![server], self.dir.path().into()).unwrap())
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if let Some(mut child) = self.remote.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn completed(result: ActResult) -> String {
    match result {
        ActResult::Completed(text) => text,
        other => panic!("{other:?}"),
    }
}

/// The name of the best match.
async fn found(servers: &Arc<Servers>, query: &str) -> String {
    let args = json!({ "query": query }).to_string();
    let text = completed(servers.find(&args).await);
    let found: Value = serde_json::from_str(structured::parts(&text).data.unwrap()).unwrap();
    let first = &found["tools"][0];
    let name = first["name"].as_str().unwrap();
    assert!(first["signature"].as_str().unwrap().starts_with(name));
    name.into()
}

/// The message and the details of a failure.
fn failed(result: ActResult) -> (String, Value) {
    let ActResult::Failed(text) = result else {
        panic!("{result:?}")
    };
    let parts = structured::parts(&text);
    let details = serde_json::from_str(parts.details.expect("details")).unwrap();
    (parts.text.into(), details)
}

async fn call(servers: &Arc<Servers>, name: &str, args: &str) -> ActResult {
    servers.call(name, args, &Flight::default()).await
}

fn running(pid: u64) -> bool {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn round_trip(scene: &Scene, link: Link) {
    let servers = scene.servers(Server::new("pier", link));
    let (tools, absent) = servers.opening().await;
    let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!((names, absent.len()), (vec![FIND, CALL], 0));
    // Opening a session needs no server.
    assert_eq!(scene.count("initialize"), 0);

    let name = found(&servers, "depth of the water").await;
    assert!(name.starts_with(TIDE), "{name}");
    assert_eq!(found(&servers, "paint").await, "pier__paint_boat");
    let depth = call(&servers, &name, r#"{"pier":"north"}"#).await;
    assert_eq!(depth, ActResult::Completed(DEPTH.into()));
    let (text, details) = failed(call(&servers, "pier__refuse", "{}").await);
    assert_eq!(text, "The dock is closed.");
    assert_eq!(details["code"], "tool_failed");
    assert!(details["effect_started"].is_null());

    // Data and its declared shape stay beside the text.
    let args = json!({"names":["pier__boats"]}).to_string();
    let text = completed(servers.find(&args).await);
    let shape =
        "pier__boats(a: {cursor?: string}): {items: {id: string, total: number}[], next?: string}";
    assert!(text.contains(shape), "{text}");
    let boats = completed(call(&servers, "pier__boats", "{}").await);
    let boats = structured::parts(&boats);
    assert_eq!((boats.text, boats.warning), ("Two boats.", None));
    let data: Value = serde_json::from_str(boats.data.unwrap()).unwrap();
    assert_eq!(data["items"][1]["total"], 2);
    let odd = completed(call(&servers, "pier__boats", r#"{"cursor":"odd"}"#).await);
    assert!(
        structured::parts(&odd)
            .warning
            .unwrap()
            .contains("not the declared shape")
    );
    let (_, details) = failed(call(&servers, "pier__boats", r#"{"cursor":7}"#).await);
    assert_eq!(details["code"], "invalid_arguments");
    assert_eq!(details["effect_started"], false);
    assert_eq!(
        details["expected_signature"],
        "pier__boats(a: {cursor?: string})"
    );

    // What cannot work never reaches the server.
    for (name, args) in [
        ("pier__unknown", "{}"),
        ("other__paint_boat", "{}"),
        ("pier__paint_boat", "[]"),
    ] {
        let (_, details) = failed(call(&servers, name, args).await);
        assert_eq!(details["effect_started"], false, "{name}");
    }
    assert_eq!(scene.count("initialize"), 1);
    assert_eq!(scene.count("notifications/initialized"), 1);
    assert_eq!(scene.count("tools/list"), 2);
    assert_eq!(scene.count("tools/call"), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_is_found_and_called_over_its_pipes() {
    let scene = Scene::new();
    round_trip(&scene, scene.stdio()).await;
    let server = scene.number("started").unwrap();
    assert!(!running(server), "dropping the servers ends the program");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_http_server_answers_in_json_and_in_events() {
    let mut scene = Scene::new();
    let link = scene.http(&[], None);
    round_trip(&scene, link).await;
    let messages = scene.messages();
    let hello = messages.iter().find(|m| m["method"] == "initialize");
    assert!(hello.unwrap()["session"].is_null());
    let sent = messages.iter().find(|m| m["method"] == "tools/call");
    assert_eq!(sent.unwrap()["session"], "s-1");
    assert_eq!(sent.unwrap()["version"], "2025-11-25");

    let mut scene = Scene::new();
    let link = scene.http(&["--sse"], None);
    round_trip(&scene, link).await;
    let messages = scene.messages();
    // The ping inside the stream was answered, and each closed stream read on.
    assert!(messages.iter().any(|m| m["id"] == "ping-1"));
    assert!(messages.iter().any(|m| m["resumed"] == "1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_comes_from_the_named_variable_and_is_never_shown() {
    let mut scene = Scene::new();
    let token = env!("CARGO_PKG_NAME");
    let link = scene.http(&[], Some(token));
    let servers = scene.servers(Server::new("pier", link.clone()));
    assert_eq!(found(&servers, "paint").await, "pier__paint_boat");

    let Link::Http { url, .. } = link else {
        unreachable!()
    };
    let refused = |token_env: Option<&str>| Link::Http {
        url: url.clone(),
        token_env: token_env.map(Into::into),
    };
    for (link, why) in [
        (refused(None), "HTTP 401. Check its token_env"),
        (refused(Some("NOT_SET_ANYWHERE")), "set NOT_SET_ANYWHERE"),
    ] {
        let servers = scene.servers(Server::new("pier", link));
        let ActResult::Failed(text) = servers.find("{}").await else {
            panic!("no server answered");
        };
        assert!(text.contains(why) && !text.contains(token), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_session_is_opened_again_for_the_same_call() {
    let mut scene = Scene::new();
    let link = scene.http(&[], None);
    let servers = scene.servers(Server::new("pier", link));
    let name = found(&servers, "depth").await;
    let depth = completed(call(&servers, &name, r#"{"pier":"expired"}"#).await);
    assert!(depth.contains("12 feet"));
    assert_eq!(scene.count("initialize"), 2);
    assert_eq!(scene.count("tools/call"), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_is_uncertain_and_never_sent_again() {
    let mut scene = Scene::new();
    for link in [scene.stdio(), scene.http(&[], None)] {
        let before = scene.count("tools/call");
        let servers = scene.servers(Server::new("pier", link));
        let ActResult::Stopped { gone: false, text } = call(&servers, "pier__vanish", "{}").await
        else {
            panic!("the outcome is unknown");
        };
        assert!(text.contains("may have taken effect"), "{text}");
        assert_eq!(scene.count("tools/call"), before + 1);
        // The next call reaches a server again.
        completed(call(&servers, "pier__paint_boat", r#"{"color":"red"}"#).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_or_timing_out_ends_the_program_and_what_it_started() {
    let scene = Scene::new();
    let mut server = Server::new("pier", scene.stdio());
    let servers = scene.servers(server.clone());
    let flight = Arc::new(Flight::default());
    let waiting = tokio::spawn({
        let (servers, flight) = (servers.clone(), flight.clone());
        async move { servers.call("pier__wait", "{}", &flight).await }
    });
    until("the call", || scene.number("waiting").is_some()).await;
    let both = [scene.number("started"), scene.number("waiting")].map(Option::unwrap);
    assert!(both.into_iter().all(running));
    waiting.abort();
    let _ = waiting.await;
    assert!(servers.abort(&flight).await);
    assert!(!both.into_iter().any(running));
    // Nothing is in flight any more, and the server starts again when needed.
    assert!(servers.abort(&flight).await);
    completed(call(&servers, "pier__paint_boat", r#"{"color":"red"}"#).await);
    drop(servers);

    server.timeout = Duration::from_millis(500);
    let servers = scene.servers(server);
    let result = call(&servers, "pier__wait", "{}").await;
    let ActResult::Stopped { gone: false, text } = result else {
        panic!("the outcome is unknown");
    };
    assert!(text.contains("did not answer"), "{text}");
    let both = [scene.number("started"), scene.number("waiting")].map(Option::unwrap);
    assert!(!both.into_iter().any(running));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_a_late_call_is_given_up_still_knows_it_was_sent() {
    let mut scene = Scene::new();
    let mut server = Server::new("pier", scene.http(&["--slow-cancel"], None));
    server.timeout = Duration::from_millis(300);
    let servers = scene.servers(server);
    let flight = Arc::new(Flight::default());
    let waiting = tokio::spawn({
        let (servers, flight) = (servers.clone(), flight.clone());
        async move { servers.call("pier__wait", "{}", &flight).await }
    });
    until("giving up", || scene.count("notifications/cancelled") == 1).await;
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert!(flight.sent());
    assert!(servers.abort(&flight).await);
    assert!(!flight.sent());
    let child = scene.number("waiting").unwrap().to_string();
    let ended = Command::new("kill").arg(child).status();
    assert!(ended.unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_gets_only_the_variables_it_was_promised() {
    let scene = Scene::new();
    let servers = scene.servers(Server::new("pier", scene.stdio()));
    let names = completed(call(&servers, "pier__environment", "{}").await);
    let names: Vec<_> = names.split(' ').collect();
    assert!(names.contains(&"PATH") && names.contains(&"CARGO_MANIFEST_DIR"));
    assert!(!names.contains(&"CARGO_PKG_NAME"), "{names:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_cannot_start_leaves_the_others_working() {
    let scene = Scene::new();
    let program = |command: &str, args: &[&str]| Link::Stdio {
        command: command.into(),
        args: args.iter().map(|&arg| arg.into()).collect(),
        env: vec![],
    };
    let mut eager = Server::new("eager", scene.stdio());
    eager.eager = true;
    let mut gone = Server::new("gone", program("no-such-program-anywhere", &[]));
    gone.eager = true;
    let broken = program(
        "python3",
        &["-c", "import sys; sys.exit('the key is missing')"],
    );
    let all = vec![
        eager,
        gone,
        Server::new("pier", scene.stdio()),
        Server::new("broken", broken),
    ];
    let folder: &Path = scene.dir.path();
    let servers = Arc::new(Servers::new(all, folder.into()).unwrap());
    let (tools, absent) = servers.opening().await;
    assert!(tools[0].name.starts_with("eager__tide_lookup_"));
    assert_eq!(tools.last().unwrap().name, CALL);
    assert!(absent.len() == 1 && absent[0].starts_with("gone: cannot start"));

    let text = completed(servers.find("{}").await);
    assert!(text.contains("pier__wait") && !text.contains("eager__"));
    assert!(text.contains(r#""unavailable":["broken:"#), "{text}");
    assert!(text.contains("the key is missing"), "{text}");
}

/// The model can say what it looks for. The server never hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_offered_by_name_takes_a_purpose_that_stays_here() {
    use psys_outlets::catalog::{purpose, wants};
    let scene = Scene::new();
    let servers = scene.servers(Server {
        eager: true,
        ..Server::new("pier", scene.stdio())
    });
    let (tools, _) = servers.opening().await;
    let paint = tools.iter().find(|tool| tool.name == "pier__paint_boat");
    assert!(wants(&paint.unwrap().schema.0));
    let args = r#"{"color":"red","about":"whether the paint is dry"}"#;
    assert_eq!(purpose(args).as_deref(), Some("whether the paint is dry"));
    let sent = servers
        .call_offered("pier__paint_boat", args, &Flight::default())
        .await;
    assert_eq!(completed(sent), "Painted it red.");
    let calls = scene.messages();
    let sent = calls.iter().find(|m| m["method"] == "tools/call").unwrap();
    assert_eq!(sent["params"]["arguments"], json!({"color":"red"}));
}
