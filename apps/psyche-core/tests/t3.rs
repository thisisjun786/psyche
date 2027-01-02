// SPDX-License-Identifier: AGPL-3.0-only
#[path = "support/database.rs"]
mod database;
#[cfg(target_os = "linux")]
#[path = "support/process.rs"]
mod process;
mod support;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::{fs, path::Path};
use support::Gateway;

const KEY: &str = "hidden-fixture-785239";
const PRIVATE: &str = "personal-only-18275";

fn response(item: Value) -> String {
    format!(
        "data: {}\n\n",
        json!({"type":"response.completed","response":{"output":[item]}})
    )
}

fn text(s: &str) -> String {
    response(
        json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":s}]}),
    )
}

fn write(name: &str) -> String {
    response(json!({"type":"function_call","call_id":name,"name":"write",
        "arguments":json!({"path":name,"content":"scoped edit"}).to_string()}))
}

struct Client {
    child: Child,
    output: mpsc::Receiver<Value>,
    acp: bool,
}

impl Client {
    fn start(root: &Path, gateway: &Gateway, mode: &str) -> Self {
        Self::with_capabilities(root, gateway, mode, json!({"elicitation":{}}))
    }

    fn with_capabilities(root: &Path, gateway: &Gateway, mode: &str, capabilities: Value) -> Self {
        Self::with_key(root, gateway, mode, capabilities, KEY)
    }
    fn with_key(
        root: &Path,
        gateway: &Gateway,
        mode: &str,
        capabilities: Value,
        key: &'static str,
    ) -> Self {
        Self::launch(support::binary(), root, gateway, mode, capabilities, key)
    }
    fn launch(
        mut program: Command,
        root: &Path,
        gateway: &Gateway,
        mode: &str,
        capabilities: Value,
        key: &str,
    ) -> Self {
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("AGENTS.md"), PRIVATE).unwrap();
        let mut child = program
            .current_dir(&work)
            .env("PSYCHE_HOME", root.join("home"))
            .env("PSYCHE_ENGINES", "moirai,cradle")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_MODEL", "fixture")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", key)
            .args(["t3", mode])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                assert!(!line.contains(PRIVATE));
                if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            output,
            acp: mode == "acp",
        };
        let version = if client.acp {
            json!(1)
        } else {
            json!("2025-06-18")
        };
        client.call(1,"initialize",json!({"protocolVersion":version,"capabilities":capabilities,"clientInfo":{"name":"fixture","version":"1"}}));
        assert_eq!(client.result(1)["protocolVersion"], version);
        if !client.acp {
            client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
            client.call(2, "tools/list", json!({}));
            assert!(
                client.result(2)["tools"]
                    .to_string()
                    .contains("psyche_prompt")
            );
        }
        client
    }
    fn send(&mut self, packet: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{packet}").unwrap();
    }
    fn call(&mut self, id: u64, method: &str, params: Value) {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
    }
    fn next(&self) -> Value {
        self.output.recv_timeout(Duration::from_secs(15)).unwrap()
    }
    fn result(&self, id: u64) -> Value {
        let packet = self.next();
        assert_eq!(packet["id"], id, "{packet}");
        assert!(packet.get("error").is_none(), "{packet}");
        packet["result"].clone()
    }
    fn open(&mut self, id: u64, root: &Path) -> Value {
        if self.acp {
            self.call(
                id,
                "session/new",
                json!({"cwd":root.join("work"),"mcpServers":[]}),
            );
            self.result(id)["sessionId"].clone()
        } else {
            self.call(
                id,
                "tools/call",
                json!({"name":"psyche_open","arguments":{}}),
            );
            self.result(id)["structuredContent"]["sessionId"].clone()
        }
    }
    fn prompt(&mut self, id: u64, session: &Value, prompt: &str) {
        if self.acp {
            self.call(
                id,
                "session/prompt",
                json!({"sessionId":session,"prompt":[{"type":"text","text":prompt}]}),
            )
        } else {
            self.call(id,"tools/call",json!({"name":"psyche_prompt","arguments":{"sessionId":session,"text":prompt},"_meta":{"progressToken":id}}))
        }
    }
    fn question(&self, file: &str) -> Value {
        self.asked(file, "scoped edit")
    }
    fn asked(&self, file: &str, content: &str) -> Value {
        let packet = self.next();
        assert_eq!(
            packet["method"],
            if self.acp {
                "session/request_permission"
            } else {
                "elicitation/create"
            },
            "{packet}"
        );
        assert!(packet["params"].to_string().contains(file));
        assert!(packet["params"].to_string().contains(content));
        packet["id"].clone()
    }
    fn decide(&mut self, id: &Value, allow: bool) {
        let result = if self.acp {
            json!({"outcome":{"outcome":"selected","optionId":if allow {"allow"} else {"deny"}}})
        } else {
            json!({"action":"accept","content":{"decision":if allow {"allow"} else {"deny"}}})
        };
        self.send(json!({"jsonrpc":"2.0","id":id,"result":result}));
    }
    fn finished(&self, id: u64, expected: &str) -> Value {
        let mut streamed = String::new();
        loop {
            let packet = self.next();
            if packet["id"] == id {
                if self.acp {
                    assert_eq!(packet["result"]["stopReason"], "end_turn", "{packet}");
                } else {
                    assert!(
                        packet["result"]["content"][0]["text"]
                            .as_str()
                            .unwrap()
                            .contains(expected)
                    );
                }
                assert!(streamed.contains(expected), "{streamed}");
                return packet["result"].clone();
            }
            assert_eq!(
                packet["method"],
                if self.acp {
                    "session/update"
                } else {
                    "notifications/progress"
                },
                "{packet}"
            );
            let chunk = if self.acp {
                &packet["params"]["update"]["content"]["text"]
            } else {
                &packet["params"]["message"]
            };
            streamed.push_str(chunk.as_str().unwrap());
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.child.stdin.take().is_none() {
            return;
        }
        let status = self.child.wait().unwrap();
        if !std::thread::panicking() {
            assert!(status.success())
        }
    }
}

#[test]
fn acp_streams_text_unchanged_and_reloads_only_bridge_history() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![
        text(&format!("first {KEY} answer")),
        text("continued"),
    ]);
    let mut c = Client::start(root.path(), &server, "acp");
    c.call(
        2,
        "session/load",
        json!({"sessionId":"personal","cwd":root.path().join("work"),"mcpServers":[]}),
    );
    assert!(c.next().get("error").is_some());
    let s = c.open(3, root.path());
    c.prompt(4, &s, "remember blue");
    c.finished(4, &format!("first {KEY} answer"));
    drop(c);
    let mut c = Client::start(root.path(), &server, "acp");
    c.call(
        5,
        "session/load",
        json!({"sessionId":s,"cwd":root.path().join("work"),"mcpServers":[]}),
    );
    assert!(c.next().to_string().contains("remember blue"));
    assert!(c.next().to_string().contains("first"));
    c.result(5);
    c.prompt(6, &s, "continue");
    c.finished(6, "continued");
    assert!(server.requests()[1].to_string().contains("remember blue"));
    assert!(
        !server
            .requests()
            .iter()
            .any(|r| r.to_string().contains(PRIVATE))
    );
}

#[test]
fn each_protocol_binds_approval_to_one_act_where_a_person_wants_questions() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let shell = response(
            json!({"type":"function_call","call_id":"outside","name":"shell",
            "arguments":json!({"command":"touch outside"}).to_string()}),
        );
        let server = Gateway::new(vec![
            write("refused"),
            text("denied"),
            write("agreed"),
            text("saved"),
            shell,
            text("blocked"),
        ]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "first");
        let first = c.question("refused");
        c.decide(&first, false);
        c.finished(4, "denied");
        c.prompt(5, &s, "second");
        let second = c.question("agreed");
        assert_ne!(first, second);
        c.decide(&first, true);
        c.call(6, "ping", json!({}));
        c.result(6);
        assert!(!root.path().join("work/agreed").exists());
        c.decide(&second, true);
        c.finished(5, "saved");
        assert_eq!(
            fs::read_to_string(root.path().join("work/agreed")).unwrap(),
            "scoped edit"
        );
        assert!(!root.path().join("work/refused").exists());
        c.prompt(7, &s, "try outside");
        let command = c.asked("outside", "touch");
        c.decide(&command, false);
        c.finished(7, "blocked");
        assert!(!root.path().join("work/outside").exists());
    }
}

/// Reading, writing and commands all run at once. Only wiping the home folder asks.
#[cfg(unix)]
#[test]
fn an_ordinary_session_works_without_a_question_and_still_asks_before_a_wipe() {
    let act = |id: &str, tool: &str, arguments: Value| {
        response(json!({"type":"function_call","call_id":id,"name":tool,
            "arguments":arguments.to_string()}))
    };
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![
            write("note"),
            act("look", "read", json!({"path":"note"})),
            act("run", "shell", json!({"command":"cp note copy"})),
            text("worked"),
            act("wipe", "shell", json!({"command":"rm -rf ~"})),
            text("kept"),
        ]);
        let mut program = support::binary();
        // A mistake in this test must never reach the real home folder.
        program
            .env_remove("PSYCHE_APPROVALS")
            .env("HOME", root.path().join("nobody"));
        let offers = json!({"elicitation":{}});
        let mut c = Client::launch(program, root.path(), &server, mode, offers, KEY);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "copy my note");
        c.finished(4, "worked");
        let copy = fs::read_to_string(root.path().join("work/copy")).unwrap();
        assert_eq!(copy, "scoped edit");
        c.prompt(5, &s, "clean up");
        let wipe = c.asked("rm -rf", "~");
        c.decide(&wipe, false);
        c.finished(5, "kept");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn work_over_t3_and_its_approvals_are_collected() {
    database::database("t3", |url| async move {
        let (root, address) = (tempfile::tempdir().unwrap(), url.clone());
        let work = move || {
            let server = Gateway::new(vec![
                write("refused"),
                text("denied"),
                write("agreed"),
                text("saved"),
            ]);
            let mut program = support::binary();
            program
                .env("PSYCHE_SEAT_STORAGE", "")
                .env("PSYCHE_SEAT_POSTGRES", address);
            let home = root.path();
            let none = json!({"elicitation":{}});
            let mut c = Client::launch(program, home, &server, "acp", none, KEY);
            let s = c.open(3, root.path());
            for (id, file, allow, end) in [
                (4, "refused", false, "denied"),
                (5, "agreed", true, "saved"),
            ] {
                c.prompt(id, &s, file);
                let question = c.question(file);
                c.decide(&question, allow);
                c.finished(id, end);
            }
        };
        tokio::task::spawn_blocking(work).await.unwrap();
        let db = database::connect(&url).await;
        let count = async |test: &str| {
            let sql = format!(
                "SELECT count(*) FROM psyche_corpus.steps s
                 JOIN psyche_corpus.episodes e ON e.id=s.episode
                 WHERE e.kind='conversation' AND {test}"
            );
            database::number(&db, &sql).await
        };
        assert_eq!(count("s.kind='words'").await, 2);
        assert_eq!(count("s.kind='answer'").await, 4);
        assert_eq!(count("s.kind='model' AND s.route='gateway'").await, 4);
        assert_eq!(count("s.kind='tool' AND s.outcome='done'").await, 1);
        assert_eq!(count("s.kind='tool' AND s.outcome='blocked'").await, 1);
        // What the person decided about each act.
        let decided = "s.body->>'stage'='question_closed' AND s.body->>'yes'=";
        assert_eq!(count(&format!("{decided}'true'")).await, 1);
        assert_eq!(count(&format!("{decided}'false'")).await, 1);
    })
    .await;
}

/// What T3 Code 0.1.18 sends back when a person presses Approve on the form of
/// an MCP server. It fills in a choice named like consent or a default, and
/// cancels a form that needs anything else.
fn t3_approves(question: &Value) -> Value {
    let schema = &question["params"]["requestedSchema"];
    let mut content = serde_json::Map::new();
    for (name, field) in schema["properties"].as_object().unwrap() {
        let consent = |value: &&Value| {
            let value = value.as_str().unwrap_or_default().to_lowercase();
            ["once", "accept", "approve", "allow"].contains(&value.as_str())
        };
        let choices = field["enum"].as_array().into_iter().flatten();
        if let Some(value) = choices.clone().find(consent) {
            content.insert(name.clone(), value.clone());
        } else if let Some(value) = field.get("default").filter(|value| !value.is_null()) {
            content.insert(name.clone(), value.clone());
        }
    }
    let required = schema["required"].as_array().into_iter().flatten();
    if required
        .filter_map(Value::as_str)
        .any(|name| !content.contains_key(name))
    {
        return json!({"action":"cancel"});
    }
    json!({"action":"accept","content":content})
}

#[test]
fn approve_and_decline_in_t3_code_reach_two_mcp_sessions_apart() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![
        write("approved"),
        write("declined"),
        text("saved"),
        text("refused"),
        write("unsure"),
        text("not saved"),
    ]);
    let mut c = Client::start(root.path(), &server, "mcp");
    let a = c.open(3, root.path());
    let b = c.open(4, root.path());
    let ask = |c: &mut Client, id, session: &Value, file: &str| {
        c.prompt(id, session, file);
        let question = c.next();
        assert_eq!(question["method"], "elicitation/create", "{question}");
        let message = question["params"]["message"].as_str().unwrap();
        assert!(message.contains(session.as_str().unwrap()) && message.contains(file));
        question
    };
    let first = ask(&mut c, 5, &a, "approved");
    let second = ask(&mut c, 6, &b, "declined");
    let answer = t3_approves(&first);
    assert_eq!(answer["action"], "accept", "T3 Code cannot fill in {first}");
    c.send(json!({"jsonrpc":"2.0","id":first["id"],"result":answer}));
    c.finished(5, "saved");
    assert!(root.path().join("work/approved").exists());
    // The other session still waits for its own answer.
    assert!(!root.path().join("work/declined").exists());
    c.send(json!({"jsonrpc":"2.0","id":second["id"],"result":{"action":"decline"}}));
    c.finished(6, "refused");
    assert!(!root.path().join("work/declined").exists());
    // Sending the form back without choosing to allow is no consent.
    let third = ask(&mut c, 7, &a, "unsure");
    let empty = json!({"action":"accept","content":{}});
    c.send(json!({"jsonrpc":"2.0","id":third["id"],"result":empty}));
    c.finished(7, "not saved");
    assert!(!root.path().join("work/unsure").exists());
}

#[test]
fn cancelling_one_live_turn_revokes_its_question_and_keeps_the_other() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![
            write("late"),
            write("keep"),
            text("kept"),
            text("ready"),
        ]);
        let mut c = Client::start(root.path(), &server, mode);
        let a = c.open(3, root.path());
        let b = c.open(4, root.path());
        c.prompt(5, &a, "stop this");
        let stale = c.question("late");
        c.prompt(6, &b, "keep this");
        let keep = c.question("keep");
        if c.acp {
            c.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":a}}));
            assert_eq!(c.result(5)["stopReason"], "cancelled");
        } else {
            c.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}));
        }
        c.decide(&stale, true);
        c.decide(&keep, true);
        c.finished(6, "kept");
        c.prompt(7, &a, "new turn");
        c.finished(7, "ready");
        assert!(root.path().join("work/keep").exists());
        assert!(!root.path().join("work/late").exists());
    }
}

#[test]
fn mcp_recovery_requires_a_new_decision_and_never_assumes_client_consent() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![
        write("recover"),
        text("recovered"),
        write("no-ui"),
        text("refused"),
    ]);
    let mut c = Client::start(root.path(), &server, "mcp");
    let s = c.open(3, root.path());
    c.prompt(4, &s, "before crash");
    let old = c.question("recover");
    c.child.kill().unwrap();
    c.child.wait().unwrap();
    c.child.stdin.take();
    drop(c);

    let mut c = Client::start(root.path(), &server, "mcp");
    let load = json!({"name":"psyche_open","arguments":{"sessionId":s}});
    let mut streaming_load = load.clone();
    streaming_load["_meta"] = json!({"progressToken":"resume"});
    c.call(3, "tools/call", streaming_load);
    let current = c.question("recover");
    assert_ne!(current, old);
    c.decide(&old, true);
    c.decide(&current, false);
    let mut streamed = String::new();
    let result = loop {
        let packet = c.next();
        if packet["id"] == 3 {
            break packet["result"].clone();
        }
        assert_eq!(packet["method"], "notifications/progress", "{packet}");
        assert_eq!(packet["params"]["progressToken"], "resume");
        streamed.push_str(packet["params"]["message"].as_str().unwrap());
    };
    assert_eq!(streamed, "recovered");
    assert_eq!(result["structuredContent"]["sessionId"], s);
    assert_eq!(result["structuredContent"]["answer"], "recovered");
    assert!(!root.path().join("work/recover").exists());
    drop(c);

    let mut c = Client::with_capabilities(root.path(), &server, "mcp", json!({}));
    c.call(3, "tools/call", load);
    c.result(3);
    c.prompt(4, &s, "without elicitation");
    c.finished(4, "refused");
    assert!(!root.path().join("work/no-ui").exists());
    assert!(server.requests()[2].to_string().contains("before crash"));
}

#[test]
fn cancellation_interrupts_a_pending_model_request_before_the_gateway_replies() {
    let root = tempfile::tempdir().unwrap();
    let (started, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let mut first = true;
    let server = Gateway::routed(1, move |_| {
        if first {
            first = false;
            started.send(()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(20));
            return None;
        }
        Some(text("after cancel"))
    });
    let mut c = Client::start(root.path(), &server, "acp");
    let s = c.open(3, root.path());
    c.prompt(4, &s, "wait");
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    c.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":s}}));
    assert_eq!(c.result(4)["stopReason"], "cancelled");
    release.send(()).unwrap();
    c.prompt(5, &s, "another turn");
    c.finished(5, "after cancel");
}

#[test]
fn a_replacement_folder_cannot_receive_a_previously_proposed_write_or_resume() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![write("draft"), text("denied")]);
    let mut c = Client::start(root.path(), &server, "acp");
    let session = c.open(3, root.path());
    c.prompt(4, &session, "write draft");
    let question = c.question("draft");
    let work = root.path().join("work");
    let old = root.path().join("original");
    fs::rename(&work, &old).unwrap();
    fs::create_dir(&work).unwrap();
    c.decide(&question, true);
    c.finished(4, "denied");
    assert!(!work.join("draft").exists() && !old.join("draft").exists());
    drop(c);
    let mut c = Client::start(root.path(), &server, "acp");
    c.call(
        3,
        "session/load",
        json!({"sessionId":session,"cwd":work,"mcpServers":[]}),
    );
    assert!(c.next().get("error").is_some());
}

/// macOS hands out temporary folders under `/var`, a link to `/private/var`.
#[cfg(unix)]
#[test]
fn a_folder_named_through_a_link_opens_and_another_folder_does_not() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![text("recorded")]);
    let link = root.path().join("link");
    let mut c = Client::start(root.path(), &server, "acp");
    std::os::unix::fs::symlink(root.path(), &link).unwrap();
    let through = link.join("work");
    c.call(3, "session/new", json!({"cwd":through,"mcpServers":[]}));
    let s = c.result(3)["sessionId"].clone();
    c.prompt(4, &s, "remember blue");
    c.finished(4, "recorded");
    drop(c);

    let mut c = Client::start(root.path(), &server, "acp");
    for cwd in [
        json!(root.path()),
        json!(root.path().join("missing")),
        json!("."),
        json!(null),
    ] {
        for method in ["session/new", "session/load"] {
            c.call(5, method, json!({"sessionId":s,"cwd":cwd,"mcpServers":[]}));
            assert_eq!(c.next()["error"]["code"], -32602, "{method} {cwd}");
        }
    }
    c.call(
        6,
        "session/load",
        json!({"sessionId":s,"cwd":through,"mcpServers":[]}),
    );
    assert!(c.next().to_string().contains("remember blue"));
    assert!(c.next().to_string().contains("recorded"));
    c.result(6);
}

/// T3 Code adds its own server, with a bearer token, to every ACP session.
#[test]
fn an_offered_mcp_server_is_named_but_never_started_or_kept() {
    const TOKEN: &str = "t3-bearer-fixture-55120";
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![text("recorded")]);
    let ran = root.path().join("ran");
    let servers = json!([{
        "name":"t3-code",
        "command":"touch",
        "args":[ran],
        "env":[{"name":"T3_ACP_MCP_AUTHORIZATION","value":format!("Bearer {TOKEN}")}],
    }]);
    let work = root.path().join("work");
    let named = json!({"psyche/unconnectedMcpServers":["t3-code"]});

    let mut c = Client::start(root.path(), &server, "acp");
    for broken in [json!({}), json!([{"command":"touch"}])] {
        c.call(3, "session/new", json!({"cwd":work,"mcpServers":broken}));
        assert_eq!(c.next()["error"]["code"], -32602);
    }
    c.call(4, "session/new", json!({"cwd":work,"mcpServers":servers}));
    let opened = c.result(4);
    assert_eq!(opened["_meta"], named);
    let s = opened["sessionId"].clone();
    c.prompt(5, &s, "remember blue");
    c.finished(5, "recorded");
    drop(c);

    let mut c = Client::start(root.path(), &server, "acp");
    c.call(
        6,
        "session/load",
        json!({"sessionId":s,"cwd":work,"mcpServers":servers}),
    );
    c.next();
    c.next();
    assert_eq!(c.result(6)["_meta"], named);
    drop(c);

    assert!(!ran.exists());
    assert!(!json!(server.requests()).to_string().contains(TOKEN));
    let mut folders = vec![root.path().to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.is_file() {
                let held = String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(TOKEN);
                assert!(!held, "{}", path.display());
            }
        }
    }
}

#[test]
fn identifiers_are_echoed_and_malformed_packets_are_not() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![]);
    let mut c = Client::start(root.path(), &server, "mcp");
    c.send(json!({"jsonrpc":"2.0","id":KEY,"method":"ping"}));
    assert_eq!(c.next()["id"], KEY);
    writeln!(c.child.stdin.as_mut().unwrap(), "bad {KEY}").unwrap();
    let error = c.next();
    assert!(error.get("error").is_some() && !error.to_string().contains(KEY));
    assert!(server.requests().is_empty());
}

#[test]
fn a_session_reopens_after_its_text_becomes_the_key() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![text("recorded"), text("again"), text("again")]);
    let mut c = Client::start(root.path(), &server, "acp");
    let s = c.open(3, root.path());
    c.prompt(4, &s, "remember synthetic-rotation-phrase");
    c.finished(4, "recorded");
    drop(c);
    for mode in ["acp", "mcp"] {
        let mut c = Client::with_key(
            root.path(),
            &server,
            mode,
            json!({}),
            "synthetic-rotation-phrase",
        );
        if c.acp {
            c.call(
                3,
                "session/load",
                json!({"sessionId":s,"cwd":root.path().join("work"),"mcpServers":[]}),
            );
            assert!(c.next().to_string().contains("synthetic-rotation-phrase"));
            assert!(c.next().to_string().contains("recorded"));
        } else {
            c.call(
                3,
                "tools/call",
                json!({"name":"psyche_open","arguments":{"sessionId":s}}),
            );
        }
        c.result(3);
        c.prompt(4, &s, "next");
        c.finished(4, "again");
    }
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn a_sentence_that_drops_an_idea_reaches_the_model_and_deletes_nothing() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("first"), text("second"), text("third")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "Add a cache to the report.");
        c.finished(4, "first");
        c.prompt(5, &s, "Forget the cache.");
        let result = c.finished(5, "second");
        assert!(result["_meta"]["psyche/withdrawal"].is_null(), "{result}");
        c.prompt(6, &s, "What is left?");
        c.finished(6, "third");
        let request = server.requests()[2].to_string();
        for words in ["Add a cache to the report.", "Forget the cache."] {
            assert!(request.contains(words), "{mode}: {request}");
        }
    }
}

/// The number of the first line that holds a text, in any journal below a folder.
fn said(folder: &Path, text: &str) -> Option<usize> {
    fs::read_dir(folder).unwrap().find_map(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return said(&path, text);
        }
        if path.extension().is_none_or(|kind| kind != "jsonl") {
            return None;
        }
        let journal = fs::read_to_string(path).unwrap();
        let line = journal.lines().position(|line| line.contains(text))?;
        Some(line + 1)
    })
}

#[test]
fn withdrawal_reports_only_matching_numbers_and_uses_the_confirmed_source() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("first"), text("second"), text("checked")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, &format!("My room number is 44172903. {PRIVATE}"));
        c.finished(4, "first");
        c.prompt(5, &s, &format!("My locker is south-8811 {PRIVATE}"));
        c.finished(5, "second");
        c.prompt(6, &s, "Don't keep my room number.");
        let result = c.finished(6, "Reply yes or no");
        let question = &result["_meta"]["psyche/withdrawal"];
        assert_eq!(question["type"], "forget_question");
        assert!(question["proposed"].is_u64(), "{question}");
        assert_eq!(question["matches"], json!([question["proposed"]]));
        c.prompt(7, &s, "no");
        let cancelled = c.finished(7, "Nothing was removed");
        assert_eq!(
            cancelled["_meta"]["psyche/withdrawal"]["type"],
            "forget_cancelled"
        );
        c.prompt(8, &s, "Don't keep my room number.");
        assert_eq!(
            c.finished(8, "Reply yes or no")["_meta"]["psyche/withdrawal"],
            *question
        );
        c.prompt(9, &s, "yes");
        let confirmed = c.finished(9, "Withdrawn from this journal");
        let receipt = &confirmed["_meta"]["psyche/withdrawal"];
        assert_eq!(receipt["type"], "forgotten");
        assert_eq!(receipt["seq"], question["proposed"]);
        assert_eq!(server.requests().len(), 2);
        c.prompt(10, &s, "What remains?");
        c.finished(10, "checked");
        let request = server.requests()[2].to_string();
        assert!(request.contains("south-8811"));
        assert!(!request.contains("44172903"));
        let number = said(&root.path().join("home/t3"), "south-8811").unwrap();
        let words = format!("Forget message {number}");
        let direct = if c.acp {
            c.prompt(11, &s, &words);
            c.finished(11, "Forgot message")
        } else {
            // MCP clients need a receipt even without progress notifications.
            c.call(
                11,
                "tools/call",
                json!({"name":"psyche_prompt",
                "arguments":{"sessionId":s,"text":words}}),
            );
            let result = c.result(11);
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Forgot message")
            );
            assert!(!result.to_string().contains("south-8811"));
            result
        };
        assert_eq!(direct["_meta"]["psyche/withdrawal"]["seq"], number);
        c.prompt(12, &s, &words);
        let empty = c.finished(12, "Nothing was removed");
        assert_eq!(
            empty["_meta"]["psyche/withdrawal"],
            json!({"type":"forget_question","matches":[],"proposed":null})
        );
        assert_eq!(server.requests().len(), 3);
    }
}

#[test]
fn an_unfinished_removal_is_reported_without_losing_a_recovered_question() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("noted"), write("recover"), text("recovered")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "My locker number is 48290173.");
        c.finished(4, "noted");
        let folder = fs::read_dir(root.path().join("home/t3")).unwrap().next();
        let stage = folder.unwrap().unwrap().path().join("engines.json.pending");
        fs::create_dir(&stage).unwrap();
        c.prompt(5, &s, "Forget message 2.");
        assert!(c.next().get("error").is_some());
        fs::remove_dir(&stage).unwrap();
        c.prompt(6, &s, "write it");
        c.question("recover");
        c.child.kill().unwrap();
        c.child.wait().unwrap();
        c.child.stdin.take();
        drop(c);

        let mut c = Client::start(root.path(), &server, mode);
        let unfinished = "was requested but not completed";
        if c.acp {
            let work = root.path().join("work");
            let params = json!({"sessionId":s,"cwd":work,"mcpServers":[]});
            c.call(3, "session/load", params);
            while !c.next().to_string().contains(unfinished) {}
        } else {
            let params = json!({"name":"psyche_open","arguments":{"sessionId":s}});
            c.call(3, "tools/call", params);
        }
        let current = c.question("recover");
        c.decide(&current, false);
        if c.acp {
            while c.next()["id"] != 3 {}
        } else {
            let notice = c.result(3)["structuredContent"]["notice"].clone();
            assert!(notice.as_str().unwrap().contains(unfinished), "{notice}");
        }
        assert!(!root.path().join("work/recover").exists());
    }
}

#[test]
fn an_unclear_exclusion_stops_before_sending_and_the_session_can_continue() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("Noted.")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        let words = "My locker is 4417 and the combo is 12-34-56, don't keep it.";
        c.prompt(4, &s, words);
        let notice = c.next();
        assert!(
            notice.to_string().contains("Nothing recorded or sent"),
            "{notice}"
        );
        assert!(server.requests().is_empty());
        c.prompt(5, &s, "Continue.");
        c.finished(5, "Noted.");
        assert!(!server.requests()[0].to_string().contains("4417"));
    }
}

#[test]
fn an_accepted_message_shows_what_core_left_out() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("Fourth floor.")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "The code is 4417. Don't save it.");
        c.finished(4, "Core left this detail out");
    }
}

#[test]
fn mcp_progress_belongs_to_one_pending_turn_and_can_be_reused_afterwards() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![
        write("held"),
        text("first answer"),
        text("second answer"),
    ]);
    let mut c = Client::start(root.path(), &server, "mcp");
    let a = c.open(3, root.path());
    let b = c.open(4, root.path());
    c.prompt(5, &a, "first session only");
    let held = c.question("held");
    let second = json!({"name":"psyche_prompt","arguments":{"sessionId":b,"text":"second session only"},
                         "_meta":{"progressToken":5}});
    c.call(6, "tools/call", second.clone());
    let rejected = c.next();
    assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    assert_eq!(server.requests().len(), 1);
    c.decide(&held, false);
    c.finished(5, "first answer");
    c.call(7, "tools/call", second);
    c.finished(7, "second answer");
    let requests = server.requests();
    assert!(!requests[1].to_string().contains("second session only"));
    assert!(!requests[2].to_string().contains("first session only"));
}

fn probe_ids(mode: &str, key: &str, address: &str, ids: &[&str]) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    // One connection names the key directly, the other its file.
    let mut judgment = key.to_owned();
    if mode == "mcp" {
        let file = root.path().join("judgment-key");
        fs::write(&file, &judgment).unwrap();
        judgment = format!("RIYA_FILE:{}", file.display());
    }
    let mut child = support::binary()
        .current_dir(work)
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("ICARUS_BASE_URL", "http://127.0.0.1:1")
        .env("ICARUS_API_KEY", key)
        .env("PSYCHE_JUDGMENT_URL", "http://127.0.0.1:1")
        .env("PSYCHE_JUDGMENT_MODEL", "fixture")
        .env("PSYCHE_JUDGMENT_API_KEY", judgment)
        .env("PSYCHE_SEAT_STORAGE", "")
        .env("PSYCHE_SEAT_POSTGRES", address)
        .stderr(Stdio::piped())
        .args(["t3", mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    for id in ids {
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"ping","id":id})
        )
        .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn short_credentials_start_the_bridge_and_a_wrong_address_does_not() {
    for mode in ["acp", "mcp"] {
        for address in ["host=/a", "host=/a password=tiny"] {
            // An identifier that equals a credential is an ordinary one.
            let result = probe_ids(mode, "none", address, &["none"]);
            assert!(result.status.success(), "{result:?}");
            let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(reply["id"], "none");
        }
        let refused = probe_ids(mode, "none", "host=remote.invalid password=tiny", &[]);
        assert_eq!(refused.status.code(), Some(3));
        assert!(!String::from_utf8_lossy(&refused.stderr).contains("tiny"));
    }
}

#[test]
fn a_local_model_with_a_placeholder_key_answers() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("none of them")]);
        let capabilities = json!({"elicitation":{}});
        let mut c = Client::with_key(root.path(), &server, mode, capabilities, "none");
        let s = c.open(3, root.path());
        c.prompt(4, &s, "Which files changed?");
        c.finished(4, "none of them");
    }
}

#[test]
fn a_working_folder_may_hold_the_home_whose_records_stay_out_of_reach() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("work/.psyche")).unwrap();
        std::os::unix::fs::symlink("work/.psyche", root.path().join("home")).unwrap();
        let server = Gateway::new(vec![
            write(".psyche/t3/forged"),
            text("refused"),
            write("agreed"),
            text("saved"),
        ]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, "first");
        let first = c.question(".psyche/t3/forged");
        c.decide(&first, true);
        c.finished(4, "refused");
        c.prompt(5, &s, "second");
        let second = c.question("agreed");
        c.decide(&second, true);
        c.finished(5, "saved");
        assert!(root.path().join("work/.psyche/t3").is_dir());
        assert!(!root.path().join("work/.psyche/t3/forged").exists());
        assert!(root.path().join("work/agreed").exists());
    }
}

/// A real `psyche` whose tool worker starts a process of its own and stays, so
/// that a test can end the turn while the tool runs.
#[cfg(target_os = "linux")]
mod held {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Instant};

    pub struct Held {
        pub client: Client,
        pub session: Value,
        tree: Vec<u32>,
    }

    fn program(root: &Path, nohup: bool) -> Command {
        let bin = root.join("bin");
        let built = support::binary().get_program().to_owned();
        if !bin.exists() {
            fs::create_dir(&bin).unwrap();
            fs::copy(&built, bin.join("psyche")).unwrap();
            // Like the real one, it does nothing before the request arrives. A
            // launch that is called off ends its input without one.
            let hello = std::str::from_utf8(psys_tools::catalog::WORKER_HELLO).unwrap();
            let worker = format!(
                "#!/bin/sh\nprintf '%s\\n' '{}' >&2\ntest \"$(wc -c)\" -gt 0 || exit\nsleep 60 &\necho $$ $! > pids.new\nmv pids.new pids\nwait\n",
                hello.trim()
            );
            fs::write(bin.join("psyche-worker"), worker).unwrap();
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(bin.join("psyche-worker"), mode).unwrap();
        }
        let mut command = Command::new(if nohup {
            PathBuf::from("/usr/bin/nohup")
        } else {
            bin.join("psyche")
        });
        command
            .env_clear()
            .env("PSYCHE_SEAT_STORAGE", "file")
            .env("PSYCHE_PRESET", "companion")
            .env("PSYCHE_APPROVALS", "every");
        if nohup {
            command.arg(bin.join("psyche"));
        }
        command
    }

    impl Held {
        pub fn start(root: &Path, server: &Gateway, mode: &str, nohup: bool) -> Self {
            let asked = json!({"elicitation":{}});
            let program = program(root, nohup);
            let mut client = Client::launch(program, root, server, mode, asked, KEY);
            let session = client.open(3, root);
            client.prompt(4, &session, "write it");
            let question = client.question("held");
            client.decide(&question, true);
            let file = root.join("work/pids");
            let deadline = Instant::now() + Duration::from_secs(15);
            let pids = loop {
                if let Ok(pids) = fs::read_to_string(&file) {
                    break pids;
                }
                assert!(Instant::now() < deadline, "the worker did not start");
                std::thread::sleep(Duration::from_millis(10));
            };
            let tree: Vec<_> = pids
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
            let held = Self {
                client,
                session,
                tree,
            };
            assert_eq!(held.running().len(), 2);
            held
        }

        pub fn running(&self) -> Vec<u32> {
            let alive = |pid: &&u32| process::parent(**pid).is_some();
            self.tree.iter().filter(alive).copied().collect()
        }

        pub fn signal(&self, name: &str) {
            let id = self.client.child.id().to_string();
            assert!(
                Command::new("kill")
                    .args([name, &id])
                    .status()
                    .unwrap()
                    .success()
            );
        }

        /// How the bridge ended by itself.
        pub fn ended(&mut self) -> Option<i32> {
            let deadline = Instant::now() + Duration::from_secs(15);
            let status = loop {
                if let Some(status) = self.client.child.try_wait().unwrap() {
                    break status;
                }
                assert!(Instant::now() < deadline, "the bridge did not end");
                std::thread::sleep(Duration::from_millis(10));
            };
            self.client.child.stdin.take();
            status.code()
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            for pid in self.running() {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cancelling_a_running_tool_ends_its_processes_and_keeps_the_session() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![write("held"), text("ready")]);
        let mut held = held::Held::start(root.path(), &server, mode, false);
        let session = held.session.clone();
        let c = &mut held.client;
        if c.acp {
            let params = json!({"sessionId":session});
            c.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":params}));
            assert_eq!(c.result(4)["stopReason"], "cancelled");
            c.prompt(5, &session, "next");
        } else {
            let params = json!({"requestId":4});
            c.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":params}));
            // A cancelled MCP call has no answer. The session is busy until
            // the tool is gone.
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !held.running().is_empty() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                held.client.prompt(5, &session, "next");
                let packet = held.client.next();
                if packet["method"] == "notifications/progress" {
                    assert_eq!(packet["params"]["message"], "ready");
                    break;
                }
                assert_eq!(packet["error"]["message"], "Session is busy", "{packet}");
                assert!(std::time::Instant::now() < deadline);
            }
            held.client.result(5);
            assert!(!root.path().join("work/held").exists());
            continue;
        }
        assert!(held.running().is_empty());
        held.client.finished(5, "ready");
        assert!(!root.path().join("work/held").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_bridge_that_ends_takes_its_tools_along_and_the_session_reopens() {
    for (mode, signal, code) in [
        ("acp", None, 0),
        ("mcp", None, 0),
        ("acp", Some("-TERM"), 143),
        ("mcp", Some("-INT"), 130),
        ("acp", Some("-HUP"), 143),
        ("mcp", Some("-HUP"), 143),
    ] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![write("held"), text("resumed")]);
        let mut held = held::Held::start(root.path(), &server, mode, false);
        match signal {
            Some(name) => held.signal(name),
            None => drop(held.client.child.stdin.take()),
        }
        assert_eq!(held.ended(), Some(code), "{mode} {signal:?}");
        assert!(held.running().is_empty(), "{mode} {signal:?}");

        // The stopped turn does not continue by itself.
        let session = held.session.clone();
        let mut c = Client::start(root.path(), &server, mode);
        if c.acp {
            let work = root.path().join("work");
            let params = json!({"sessionId":session,"cwd":work,"mcpServers":[]});
            c.call(3, "session/load", params);
            assert!(c.next().to_string().contains("write it"));
        } else {
            let params = json!({"name":"psyche_open","arguments":{"sessionId":session}});
            c.call(3, "tools/call", params);
        }
        c.result(3);
        assert_eq!(server.requests().len(), 1);
        c.prompt(4, &session, "go on");
        c.finished(4, "resumed");
        assert!(server.requests()[1].to_string().contains("write it"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_bridge_under_nohup_outlives_its_terminal() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![write("held")]);
    let mut held = held::Held::start(root.path(), &server, "acp", true);
    held.signal("-HUP");
    held.client.call(5, "ping", json!({}));
    held.client.result(5);
    assert_eq!(held.running().len(), 2);
    held.client.child.stdin.take();
    assert_eq!(held.ended(), Some(0));
    assert!(held.running().is_empty());
}
