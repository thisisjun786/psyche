// SPDX-License-Identifier: AGPL-3.0-only
use crate::support::{self, Gateway};
use psys_types::Format;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(15);

pub(crate) fn reply(format: Format, call: Option<(&str, &str, Value)>) -> String {
    let events = match format {
        Format::Messages => {
            let (block, stop) = match call {
                Some((id, name, args)) => (
                    json!({"type":"tool_use","id":id,"name":name,"input":args}),
                    "tool_use",
                ),
                None => (json!({"type":"text","text":"fresh-answer"}), "end_turn"),
            };
            vec![
                json!({"type":"message_start","message":{}}),
                json!({"type":"content_block_start","index":0,"content_block":block}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":stop}}),
                json!({"type":"message_stop"}),
            ]
        }
        Format::Responses => {
            let item = match call {
                Some((id, name, args)) => json!({
                    "type":"function_call","call_id":id,"name":name,"arguments":args.to_string()
                }),
                None => json!({"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"fresh-answer"}]}),
            };
            vec![json!({"type":"response.completed","response":{"output":[item]}})]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

pub(crate) struct Rpc {
    child: Child,
    events: mpsc::Receiver<Value>,
}

impl Rpc {
    pub(crate) fn open(root: &Path, gateway: &Gateway, format: Format) -> Self {
        let mut command = support::binary();
        command
            .current_dir(root.join("work"))
            .env("PSYCHE_HOME", root.join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", format.name())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args([
                "rpc",
                "--session",
                "parent",
                "--model",
                "fixture",
                "--sessions",
            ])
            .arg(root.join("sessions"));
        let rpc = Self::spawn(&mut command);
        rpc.until("ready");
        rpc
    }

    pub(crate) fn spawn(command: &mut std::process::Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let event = serde_json::from_str(&line.unwrap()).unwrap();
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        Self { child, events }
    }

    pub(crate) fn send(&mut self, request: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    pub(super) fn next_event(&self, deadline: Instant) -> Value {
        self.events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("waiting for RPC event")
    }

    pub(crate) fn until(&self, kind: &str) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            let event = self.next_event(deadline);
            if event["type"] == kind {
                return event;
            }
            assert!(
                matches!(
                    event["type"].as_str(),
                    Some(
                        "usage"
                            | "text"
                            | "placed"
                            | "permission_closed"
                            | "tool_started"
                            | "tool_ended"
                            | "tool_progress"
                            | "task_started"
                            | "task_ended"
                            | "child_started"
                            | "child_activity"
                            | "child_ended"
                    )
                ),
                "waiting for {kind}, got {event}"
            );
        }
    }

    /// Like `until`, but lets any other event pass.
    #[allow(dead_code)]
    pub(crate) fn reaches(&self, kind: &str) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            let event = self.next_event(deadline);
            if event["type"] == kind {
                return event;
            }
        }
    }

    pub(crate) fn prompt(&mut self, text: &str) -> Value {
        self.send(json!({"type":"prompt","id":1,"text":text}));
        let accepted = self.until("accepted");
        assert_eq!(accepted["id"], 1);
        accepted["run"].clone()
    }

    /// Nothing in the process gets to clean up.
    #[allow(dead_code)]
    pub(crate) fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    pub(crate) fn finish(mut self, code: i32) {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(code), "{status}");
                return;
            }
            assert!(Instant::now() < deadline, "RPC did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
