// SPDX-License-Identifier: AGPL-3.0-only
mod support;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Stdio};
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
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("AGENTS.md"), PRIVATE).unwrap();
        let mut child = support::binary()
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
                assert!(!line.contains(key) && !line.contains(PRIVATE));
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
        assert!(packet["params"].to_string().contains("scoped edit"));
        packet["id"].clone()
    }
    fn decide(&mut self, id: &Value, allow: bool) {
        let result = if self.acp {
            json!({"outcome":{"outcome":"selected","optionId":if allow {"allow"} else {"deny"}}})
        } else {
            json!({"action":"accept","content":{"allow":allow}})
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
fn acp_masks_stream_and_reloads_only_bridge_history() {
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
    c.finished(4, "«redacted-secret»");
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
fn each_protocol_binds_approval_to_one_act_and_denies_shell() {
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
        c.finished(7, "blocked");
        assert!(!root.path().join("work/outside").exists());
        assert!(!server.requests()[0]["tools"].to_string().contains("shell"));
    }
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

#[test]
fn identifiers_and_malformed_packets_cannot_echo_credentials() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![]);
    let mut c = Client::start(root.path(), &server, "mcp");
    c.send(json!({"jsonrpc":"2.0","id":KEY,"method":"ping"}));
    assert!(c.next()["id"].is_null());
    writeln!(c.child.stdin.as_mut().unwrap(), "bad {KEY}").unwrap();
    assert!(c.next().get("error").is_some());
    let s = c.open(3, root.path());
    c.call(4,"tools/call",json!({"name":"psyche_prompt","arguments":{"sessionId":s,"text":"test"},"_meta":{"progressToken":KEY}}));
    assert!(c.next().get("error").is_some());
    assert!(server.requests().is_empty());
}

#[test]
fn rotating_the_key_prevents_replay_or_resending_previously_visible_credentials() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![text("recorded")]);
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
        } else {
            c.call(
                3,
                "tools/call",
                json!({"name":"psyche_open","arguments":{"sessionId":s}}),
            );
        }
        assert!(c.next().get("error").is_some());
        c.prompt(4, &s, "next");
        assert!(c.next().get("error").is_some());
    }
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn numeric_request_ids_are_also_checked_before_echo() {
    let root = tempfile::tempdir().unwrap();
    let server = Gateway::new(vec![]);
    let mut c = Client::with_key(root.path(), &server, "acp", json!({}), "83742913");
    c.call(83742913, "ping", json!({}));
    assert!(c.next()["id"].is_null());
}

#[test]
fn withdrawal_reports_only_matching_numbers_and_uses_the_confirmed_source() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![text("first"), text("second"), text("checked")]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(4, &s, &format!("My locker is north-4422 {PRIVATE}"));
        c.finished(4, "first");
        c.prompt(5, &s, &format!("My locker is south-8811 {PRIVATE}"));
        c.finished(5, "second");
        c.prompt(6, &s, "Forget my locker");
        let result = c.finished(6, "Reply yes or no");
        let question = &result["_meta"]["psyche/withdrawal"];
        assert_eq!(question["type"], "forget_question");
        let matches = question["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        assert!(matches[0].as_u64().unwrap() < matches[1].as_u64().unwrap());
        assert_eq!(question["proposed"], matches[1]);
        c.prompt(7, &s, "no");
        let cancelled = c.finished(7, "Nothing was removed");
        assert_eq!(
            cancelled["_meta"]["psyche/withdrawal"]["type"],
            "forget_cancelled"
        );
        c.prompt(8, &s, "Forget my locker");
        assert_eq!(
            c.finished(8, "Reply yes or no")["_meta"]["psyche/withdrawal"],
            *question
        );
        c.prompt(9, &s, "yes");
        let confirmed = c.finished(9, "Withdrawn from this journal");
        let receipt = &confirmed["_meta"]["psyche/withdrawal"];
        assert_eq!(receipt["type"], "forgotten");
        assert_eq!(receipt["seq"], matches[1]);
        assert_eq!(server.requests().len(), 2);
        c.prompt(10, &s, "What remains?");
        c.finished(10, "checked");
        let request = server.requests()[2].to_string();
        assert!(request.contains("north-4422"));
        assert!(!request.contains("south-8811"));
        let direct = if c.acp {
            c.prompt(11, &s, "Forget my locker");
            c.finished(11, "Forgot message")
        } else {
            // MCP clients need a receipt even without progress notifications.
            c.call(
                11,
                "tools/call",
                json!({"name":"psyche_prompt",
                "arguments":{"sessionId":s,"text":"Forget my locker"}}),
            );
            let result = c.result(11);
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Forgot message")
            );
            assert!(!result.to_string().contains("north-4422"));
            result
        };
        assert_eq!(direct["_meta"]["psyche/withdrawal"]["seq"], matches[0]);
        c.prompt(12, &s, "Forget my locker");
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
        c.prompt(
            5,
            &s,
            "Forget the message where I told you my locker number.",
        );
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
fn a_refused_message_tells_the_client_how_to_rephrase_it() {
    for mode in ["acp", "mcp"] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![]);
        let mut c = Client::start(root.path(), &server, mode);
        let s = c.open(3, root.path());
        c.prompt(
            4,
            &s,
            "My locker is 4417 and the combo is 12-34-56, don't keep it.",
        );
        let answer = c.next();
        assert_eq!(answer["id"], 4, "{answer}");
        let cause = answer["error"]["message"].as_str().unwrap();
        assert!(cause.contains("Please state one detail"), "{answer}");
        assert!(!answer.to_string().contains("4417"));
        assert!(server.requests().is_empty());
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

fn probe_ids(mode: &str, address: &str, ids: &[&str]) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    // One connection names the key directly, the other its file.
    let mut judgment = "judgment-fixture".to_owned();
    if mode == "mcp" {
        let file = root.path().join("judgment-key");
        fs::write(&file, &judgment).unwrap();
        judgment = format!("RIYA_FILE:{}", file.display());
    }
    let mut child = support::binary()
        .current_dir(work)
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("ICARUS_BASE_URL", "http://127.0.0.1:1")
        .env("ICARUS_API_KEY", KEY)
        .env("PSYCHE_JUDGMENT_URL", "http://127.0.0.1:1")
        .env("PSYCHE_JUDGMENT_MODEL", "fixture")
        .env("PSYCHE_JUDGMENT_API_KEY", judgment)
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
fn auxiliary_credentials_are_never_echoed_as_rpc_ids() {
    for mode in ["acp", "mcp"] {
        let result = probe_ids(
            mode,
            "postgres://local:seat%2Dfixture@localhost/db",
            &["judgment-fixture", "seat-fixture", "seat%2Dfixture"],
        );
        assert!(result.status.success());
        let replies: Vec<Value> = serde_json::Deserializer::from_slice(&result.stdout)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(replies.len(), 3);
        assert!(
            replies
                .iter()
                .all(|reply| reply["id"].is_null() && reply["error"]["code"] == -32600)
        );
    }
}

#[test]
fn a_short_socket_address_is_masked_but_only_passwords_need_eight_bytes() {
    for mode in ["acp", "mcp"] {
        let address = "host=/a";
        let result = probe_ids(mode, address, &[address]);
        assert!(result.status.success());
        let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(reply["id"].is_null());
        assert_eq!(reply["error"]["code"], -32600);

        let refused = probe_ids(mode, "host=/a password=tiny", &[]);
        assert_eq!(refused.status.code(), Some(3));
        assert!(String::from_utf8_lossy(&refused.stderr).contains("eight bytes"));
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
