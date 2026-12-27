// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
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
            .env("ICARUS_API_KEY", KEY)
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
                assert!(!line.contains(KEY) && !line.contains(PRIVATE));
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
        client.call(1,"initialize",json!({"protocolVersion":version,"capabilities":{"elicitation":{}},"clientInfo":{"name":"fixture","version":"1"}}));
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
    fn finished(&self, id: u64, expected: &str) {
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
                break;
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
        self.child.stdin.take();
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
