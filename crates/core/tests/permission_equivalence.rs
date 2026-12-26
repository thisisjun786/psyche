// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_record::Sessions;
use psyche_types::{Entry, Format, How, Owner, SessionKey};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use support::Gateway;

const LIMIT: Duration = Duration::from_secs(15);

fn binary() -> Command {
    let mut cmd = std::env::var_os("PSYCHE_TEST_INSTALLED")
        .map(Command::new)
        .unwrap_or_else(support::binary);
    cmd.env_clear();
    cmd
}

fn parent_key() -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    }
}

fn journal_path(root: &Path, key: &SessionKey) -> PathBuf {
    let file = format!(
        "s{}.jsonl",
        base16ct::lower::encode_string(key.name.as_bytes())
    );
    fs::read_dir(root.join("sessions"))
        .unwrap()
        .map(|dir| dir.unwrap().path().join(&file))
        .find(|path| path.is_file())
        .unwrap()
}

fn reply<'a>(format: Format, calls: impl IntoIterator<Item = (&'a str, &'a str, Value)>) -> String {
    let events = match format {
        Format::Messages => {
            let mut blocks: Vec<_> = calls
                .into_iter()
                .map(|(id, name, args)| json!({"type":"tool_use","id":id,"name":name,"input":args}))
                .collect();
            let stop = if blocks.is_empty() {
                blocks.push(json!({"type":"text","text":"finished"}));
                "end_turn"
            } else {
                "tool_use"
            };
            let mut events = vec![json!({"type":"message_start","message":{}})];
            for (index, block) in blocks.into_iter().enumerate() {
                events.push(
                    json!({"type":"content_block_start","index":index,"content_block":block}),
                );
                events.push(json!({"type":"content_block_stop","index":index}));
            }
            events.push(json!({"type":"message_delta","delta":{"stop_reason":stop}}));
            events.push(json!({"type":"message_stop"}));
            events
        }
        Format::Responses => {
            let mut output = vec![];
            for (id, name, args) in calls {
                output.push(json!({
                    "type":"function_call","call_id":id,"name":name,"arguments":args.to_string()
                }));
            }
            if output.is_empty() {
                output.push(json!({"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"finished"}]}));
            }
            vec![json!({"type":"response.completed","response":{"output":output}})]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn base_cmd(root: &Path, format: Format, gateway: &Gateway, mode: &str, key: &str) -> Command {
    let mut cmd = binary();
    cmd.current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", key)
        .env("PSYCHE_FORMAT", format.name())
        .env("PSYCHE_ENGINES", "none")
        .args([mode, "--session", "parent", "--model", "fixture"]);
    cmd
}

fn run_cmd(root: &Path, format: Format, gateway: &Gateway, allow: &str, prompt: &str) -> Output {
    let mut cmd = base_cmd(root, format, gateway, "run", "fixture-only");
    if !allow.is_empty() {
        cmd.args(["--allow", allow]);
    }
    cmd.arg(prompt).output().unwrap()
}

struct Rpc {
    child: std::process::Child,
    events: mpsc::Receiver<Value>,
}

impl Rpc {
    fn open(root: &Path, format: Format, gateway: &Gateway) -> Self {
        let mut child = base_cmd(root, format, gateway, "rpc", "fixture-only")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let Ok(line) = line else { break };
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    break;
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        let rpc = Self { child, events };
        rpc.until("ready");
        rpc
    }

    fn send(&mut self, request: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    fn until(&self, kind: &str) -> Value {
        let deadline = Instant::now() + LIMIT;
        let mut seen = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|err| panic!("waiting for {kind}: {err}; saw {seen:?}"));
            if event["type"] == kind {
                return event;
            }
            seen.push(event);
        }
    }

    fn prompt(&mut self, text: &str) -> Value {
        self.send(json!({"type":"prompt","id":1,"text":text}));
        self.until("accepted")["run"].clone()
    }

    fn finish(mut self, code: i32) {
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

fn truncate_before(bytes: &str, needle: &str, include_line: bool) -> String {
    let lines: Vec<&str> = bytes.lines().collect();
    let idx = lines
        .iter()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("missing line containing {needle}"));
    let end = if include_line { idx + 1 } else { idx };
    assert!(end > 0);
    lines[..end].join("\n") + "\n"
}

fn tool_outcome(root: &Path, call_id: &str) -> Option<How> {
    Sessions::at(root.join("sessions"))
        .entries(&parent_key())
        .unwrap()
        .items
        .iter()
        .find_map(|item| match &item.event {
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. }
                if id == call_id =>
            {
                Some(*how)
            }
            _ => None,
        })
}

#[test]
fn case1_unknown_outcome_is_never_repeated_even_with_allow_all() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let shell_call = (
            "s1",
            "shell",
            json!({"command": "echo once >> launches; echo ok"}),
        );
        let seed = Gateway::new(vec![reply(format, [shell_call.clone()]), reply(format, [])]);
        let seeded = run_cmd(root.path(), format, &seed, "shell", "initial");
        assert_eq!(seeded.status.code(), Some(0), "{seeded:?}");

        let path = journal_path(root.path(), &parent_key());
        let raw = fs::read_to_string(&path).unwrap();
        // Cut right after the launch record so recovery sees an unknown outcome.
        let cut = truncate_before(&raw, r#"\"launched\":"#, true);
        fs::write(&path, cut).unwrap();
        fs::remove_file(root.path().join("work/launches")).unwrap();

        let gateway = Gateway::new(vec![reply(format, [shell_call]), reply(format, [])]);
        let output = run_cmd(root.path(), format, &gateway, "all", "continue");
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(gateway.requests().len(), 2);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Unknown outcome for tool: shell"),
            "{stderr}"
        );
        assert!(!root.path().join("work/launches").exists());
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Unknown));
        let items = Sessions::at(root.path().join("sessions"))
            .entries(&parent_key())
            .unwrap()
            .items;
        assert!(
            items
                .iter()
                .any(|i| matches!(i.event, Entry::QuestionClosed { yes: false, .. })),
            "expected risk question to be declined for repeated unknown act"
        );
    }
}

#[test]
fn case2_open_question_from_rpc_continued_with_and_without_allow() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let shell_call = ("s1", "shell", json!({"command": "echo ran >> launches"}));
        let seed_gw = Gateway::new(vec![reply(format, [shell_call])]);
        let mut rpc = Rpc::open(root.path(), format, &seed_gw);
        rpc.prompt("initial");
        let q = rpc.until("permission");
        assert_eq!(q["call"], "s1");
        rpc.child.kill().unwrap();
        rpc.child.wait().unwrap();

        let path = journal_path(root.path(), &parent_key());
        let saved = fs::read_to_string(&path).unwrap();

        for allow in ["", "shell", "all"] {
            fs::write(&path, &saved).unwrap();
            let _ = fs::remove_file(root.path().join("work/launches"));
            let gw = Gateway::new(vec![reply(format, []), reply(format, [])]);
            let output = run_cmd(root.path(), format, &gw, allow, "continue");
            assert_eq!(
                output.status.code(),
                Some(6),
                "allow={allow} reqs={:?}: {output:?}",
                gw.requests()
            );
            assert!(!gw.requests().is_empty());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("Refused tool: shell"), "{stderr}");
            assert!(!root.path().join("work/launches").exists());
            assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Blocked));
        }
    }
}

#[test]
fn case3_approved_unstarted_act_resumed_with_and_without_allow() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let shell_call = ("s1", "shell", json!({"command": "echo ran >> launches"}));
        let seed_gw = Gateway::new(vec![reply(format, [shell_call]), reply(format, [])]);
        let mut rpc = Rpc::open(root.path(), format, &seed_gw);
        let run = rpc.prompt("initial");
        let q = rpc.until("permission");
        rpc.send(json!({
            "type": "decision",
            "id": 2,
            "run": run,
            "act": q["act"],
            "revision": q["revision"],
            "permission": q["permission"],
            "allow": true
        }));
        rpc.until("done");
        rpc.finish(0);

        let path = journal_path(root.path(), &parent_key());
        let raw = fs::read_to_string(&path).unwrap();
        // Cut after approval was recorded, before the tool launched.
        let cut = truncate_before(&raw, r#"\"kind\":\"question_closed\""#, true);
        assert!(cut.contains(r#"\"yes\":true"#), "{cut}");
        assert!(!cut.contains(r#"\"launched\":"#), "{cut}");

        // With --allow shell: the approved unstarted act runs once.
        fs::write(&path, &cut).unwrap();
        let _ = fs::remove_file(root.path().join("work/launches"));
        let gw = Gateway::new(vec![reply(format, [])]);
        let output = run_cmd(root.path(), format, &gw, "shell", "continue");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(gw.requests().len(), 1);
        assert_eq!(
            fs::read_to_string(root.path().join("work/launches")).unwrap(),
            "ran\n"
        );
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Done));

        // Without --allow: refused and never launched.
        fs::write(&path, &cut).unwrap();
        let _ = fs::remove_file(root.path().join("work/launches"));
        let gw = Gateway::new(vec![reply(format, []), reply(format, [])]);
        let output = run_cmd(root.path(), format, &gw, "", "continue");
        assert_eq!(
            output.status.code(),
            Some(6),
            "reqs={:?}: {output:?}",
            gw.requests()
        );
        assert!(!gw.requests().is_empty());
        assert!(!root.path().join("work/launches").exists());
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Blocked));
    }
}

#[test]
fn case4_allow_edit_batch_refuses_shell_and_policy_refusal_stays_refused() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("note.txt"), "before\n").unwrap();
        let calls = [
            (
                "e1",
                "edit",
                json!({"path": "note.txt", "edits": [{"oldText": "before", "newText": "after"}]}),
            ),
            ("s1", "shell", json!({"command": "echo nope > ran.txt"})),
        ];
        let gw = Gateway::new(vec![reply(format, calls), reply(format, [])]);
        let output = run_cmd(root.path(), format, &gw, "edit", "go");
        assert_eq!(
            output.status.code(),
            Some(6),
            "reqs={:?}: {output:?}",
            gw.requests()
        );
        assert_eq!(gw.requests().len(), 2);
        assert_eq!(
            fs::read_to_string(work.join("note.txt")).unwrap(),
            "after\n"
        );
        assert!(!work.join("ran.txt").exists());
        assert_eq!(tool_outcome(root.path(), "e1"), Some(How::Done));
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Blocked));

        // A secret-bearing call stays refused by policy even with --allow all.
        let secret_root = tempfile::tempdir().unwrap();
        fs::create_dir(secret_root.path().join("work")).unwrap();
        let secret = "secret-token-123456";
        let secret_call = (
            "s2",
            "shell",
            json!({"command": format!("echo {secret} > leaked.txt")}),
        );
        let gw = Gateway::new(vec![reply(format, [secret_call]), reply(format, [])]);
        let output = base_cmd(secret_root.path(), format, &gw, "run", secret)
            .args(["--allow", "all", "go"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(6),
            "reqs={:?}: {output:?}",
            gw.requests()
        );
        assert_eq!(gw.requests().len(), 2);
        assert!(!secret_root.path().join("work/leaked.txt").exists());
        assert_eq!(tool_outcome(secret_root.path(), "s2"), Some(How::Blocked));
    }
}

#[test]
fn case5_chat_and_rpc_never_grant_from_allow_path_parent_and_child() {
    for format in [Format::Messages, Format::Responses] {
        // Parent in chat asks and exits 5 without running shell.
        let chat_root = tempfile::tempdir().unwrap();
        fs::create_dir(chat_root.path().join("work")).unwrap();
        let shell_call = ("s1", "shell", json!({"command": "echo ran > ran.txt"}));
        let gw = Gateway::new(vec![reply(format, [shell_call])]);
        let mut chat = base_cmd(chat_root.path(), format, &gw, "chat", "fixture-only")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(chat.stdin.take().unwrap(), "go").unwrap();
        let out = chat.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(5), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("Permission requested"));
        assert!(!chat_root.path().join("work/ran.txt").exists());

        // Parent in rpc asks for delegate and child write is still blocked (no --allow).
        let rpc_root = tempfile::tempdir().unwrap();
        fs::create_dir_all(rpc_root.path().join("work/nested")).unwrap();
        let delegate_call = (
            "delegate-call-1",
            "delegate",
            json!({
                "name": "worker",
                "task": "write the file",
                "folder": "nested",
                "tools": ["write"]
            }),
        );
        let write_call = (
            "write-call-1",
            "write",
            json!({"path": "out.txt", "content": "nope"}),
        );
        let gw = Gateway::routed(8, move |bytes| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            let is_child = body["tools"]
                .as_array()
                .is_some_and(|t| t.len() == 1 && t[0]["name"] == "write");
            let hist = body.to_string();
            Some(if is_child {
                if hist.contains("write-call-1") {
                    reply(format, [])
                } else {
                    reply(format, [write_call.clone()])
                }
            } else if hist.contains("delegate-call-1") {
                reply(format, [])
            } else {
                reply(format, [delegate_call.clone()])
            })
        });
        let mut rpc = Rpc::open(rpc_root.path(), format, &gw);
        let run = rpc.prompt("go");
        let q = rpc.until("permission");
        assert_eq!(q["call"], "delegate-call-1");
        rpc.send(json!({
            "type": "decision",
            "id": 2,
            "run": run,
            "act": q["act"],
            "revision": q["revision"],
            "permission": q["permission"],
            "allow": true
        }));
        rpc.until("done");
        rpc.finish(0);
        assert!(!rpc_root.path().join("work/nested/out.txt").exists());
    }
}

#[test]
fn case6_delegate_kind_child_still_handled_as_before() {
    for format in [Format::Messages, Format::Responses] {
        let allowed_root = tempfile::tempdir().unwrap();
        fs::create_dir_all(allowed_root.path().join("work/nested")).unwrap();
        fs::write(allowed_root.path().join("work/nested/in.txt"), "data\n").unwrap();
        let delegate_call = (
            "delegate-call-1",
            "delegate",
            json!({
                "name": "reader",
                "task": "read in.txt",
                "folder": "nested",
                "tools": ["read"]
            }),
        );
        let gw = Gateway::routed(8, move |bytes| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            let is_child = body["tools"]
                .as_array()
                .is_some_and(|t| t.len() == 1 && t[0]["name"] == "read");
            let hist = body.to_string();
            Some(if is_child || hist.contains("delegate-call-1") {
                reply(format, [])
            } else {
                reply(format, [delegate_call.clone()])
            })
        });
        let out = run_cmd(allowed_root.path(), format, &gw, "delegate", "go");
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let items = Sessions::at(allowed_root.path().join("sessions"))
            .entries(&parent_key())
            .unwrap()
            .items;
        assert!(items.iter().any(|i| {
            matches!(i.event, Entry::Question { ref call_id, .. } if call_id == "delegate-call-1")
        }));
        assert!(
            items
                .iter()
                .any(|i| matches!(i.event, Entry::QuestionClosed { yes: true, .. }))
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i.event, Entry::ChildStarted(_)))
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i.event, Entry::ChildSettled(_)))
        );

        let refused_root = tempfile::tempdir().unwrap();
        fs::create_dir_all(refused_root.path().join("work/nested")).unwrap();
        let delegate_call = (
            "d1",
            "delegate",
            json!({
                "name": "reader",
                "task": "read",
                "folder": "nested",
                "tools": ["read"]
            }),
        );
        let gw = Gateway::new(vec![reply(format, [delegate_call]), reply(format, [])]);
        let out = run_cmd(refused_root.path(), format, &gw, "", "go");
        assert_eq!(out.status.code(), Some(6), "{out:?}");
        assert!(
            !Sessions::at(refused_root.path().join("sessions"))
                .entries(&parent_key())
                .unwrap()
                .items
                .iter()
                .any(|i| matches!(i.event, Entry::ChildStarted(_)))
        );
    }
}

#[test]
fn case7_stop_or_new_immediate_message_before_start_prevents_start() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let shell_call = ("s1", "shell", json!({"command": "echo ran >> launches"}));
        let seed_gw = Gateway::new(vec![reply(format, [shell_call]), reply(format, [])]);
        let seeded = run_cmd(root.path(), format, &seed_gw, "shell", "initial");
        assert_eq!(seeded.status.code(), Some(0), "{seeded:?}");

        let path = journal_path(root.path(), &parent_key());
        let raw = fs::read_to_string(&path).unwrap();
        let cut = truncate_before(&raw, r#"\"kind\":\"answer\""#, true);
        assert!(!cut.contains(r#"\"launched\":"#), "{cut}");

        // A new immediate message on `run --allow all` blocks the unstarted act.
        fs::write(&path, &cut).unwrap();
        fs::remove_file(root.path().join("work/launches")).unwrap();
        let gw = Gateway::new(vec![reply(format, []), reply(format, [])]);
        let out = run_cmd(root.path(), format, &gw, "all", "interrupt");
        assert_eq!(out.status.code(), Some(6), "{out:?}");
        assert!(!gw.requests().is_empty());
        assert!(!root.path().join("work/launches").exists());
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Blocked));

        // A stop sent in rpc before approving prevents launch and ends Stopped.
        fs::write(&path, &cut).unwrap();
        let _ = fs::remove_file(root.path().join("work/launches"));
        let gw = Gateway::new(vec![]);
        let mut rpc = Rpc::open(root.path(), format, &gw);
        let q = rpc.until("permission");
        rpc.send(json!({"type": "stop", "id": 2, "run": q["run"]}));
        rpc.until("stopped");
        rpc.finish(130);
        assert!(!root.path().join("work/launches").exists());
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Blocked));
    }
}

#[test]
fn case8_two_outward_acts_cut_after_first_launched_before_second_judged() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let calls = [
            ("s1", "shell", json!({"command": "echo first >> launches"})),
            ("s2", "shell", json!({"command": "echo second >> launches"})),
        ];
        let seed_gw = Gateway::new(vec![reply(format, calls), reply(format, [])]);
        let seeded = run_cmd(root.path(), format, &seed_gw, "all", "initial");
        assert_eq!(seeded.status.code(), Some(0), "{seeded:?}");

        let path = journal_path(root.path(), &parent_key());
        let raw = fs::read_to_string(&path).unwrap();
        let cut = truncate_before(&raw, r#"\"launched\":"#, true);
        assert_eq!(cut.matches(r#"\"launched\":"#).count(), 1, "{cut}");
        fs::write(&path, &cut).unwrap();
        fs::remove_file(root.path().join("work/launches")).unwrap();

        let gw = Gateway::new(vec![reply(format, []), reply(format, [])]);
        let out = run_cmd(root.path(), format, &gw, "all", "continue");
        assert_eq!(out.status.code(), Some(7), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("Unknown outcome for tool: shell"),
            "{stderr}"
        );
        assert!(!root.path().join("work/launches").exists());
        assert_eq!(tool_outcome(root.path(), "s1"), Some(How::Unknown));
        assert_eq!(tool_outcome(root.path(), "s2"), Some(How::Blocked));
    }
}

#[test]
fn case9_earlier_invocation_had_allow_later_invocation_has_none() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let shell_call = ("s1", "shell", json!({"command": "echo ran >> launches"}));
        let seed_gw = Gateway::new(vec![reply(format, [shell_call]), reply(format, [])]);
        let seeded = run_cmd(root.path(), format, &seed_gw, "shell", "initial");
        assert_eq!(seeded.status.code(), Some(0), "{seeded:?}");

        let path = journal_path(root.path(), &parent_key());
        let raw = fs::read_to_string(&path).unwrap();
        for needle in [r#"\"event\":\"allowed\""#, r#"\"kind\":\"answer\""#] {
            let cut = truncate_before(&raw, needle, true);
            assert!(!cut.contains(r#"\"launched\":"#), "{needle}: {cut}");
            fs::write(&path, &cut).unwrap();
            let _ = fs::remove_file(root.path().join("work/launches"));

            let gw = Gateway::new(vec![reply(format, []), reply(format, [])]);
            let out = run_cmd(root.path(), format, &gw, "", "continue");
            assert_eq!(out.status.code(), Some(6), "{needle}: {out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("Refused tool: shell"), "{needle}: {stderr}");
            assert!(!root.path().join("work/launches").exists(), "{needle}");
            assert_eq!(
                tool_outcome(root.path(), "s1"),
                Some(How::Blocked),
                "{needle}"
            );
        }
    }
}
