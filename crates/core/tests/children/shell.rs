// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::support::{self, Gateway};
use psyche_record::Sessions;
use psyche_types::{ChildHow, Entry, Format, Owner, SessionKey};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn reply(format: Format, call: Option<(&str, &str, Value)>, text: &str) -> String {
    let (block, stop) = match (format, call) {
        (Format::Messages, Some((id, name, args))) => (
            json!({"type":"tool_use","id":id,"name":name,"input":args}),
            "tool_use",
        ),
        (Format::Messages, None) => (json!({"type":"text","text":text}), "end_turn"),
        (Format::Responses, Some((id, name, args))) => (
            json!({"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}),
            "",
        ),
        (Format::Responses, None) => (
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}),
            "",
        ),
    };
    let events = match format {
        Format::Messages => vec![
            json!({"type":"message_start","message":{}}),
            json!({"type":"content_block_start","index":0,"content_block":block}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":stop}}),
            json!({"type":"message_stop"}),
        ],
        Format::Responses => {
            vec![json!({"type":"response.completed","response":{"output":[block]}})]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn is_child(body: &Value) -> bool {
    matches!(body["tools"].as_array().map(Vec::as_slice), Some([tool]) if tool["name"] == "shell")
}

fn gateway(format: Format, restart: bool) -> Gateway {
    let mut delegate = Some(json!({
        "name":"runner","task":"Run the command","folder":"nested","tools":["shell"]
    }));
    let mut shell = Some(json!({"command":"sleep 30 & echo $$ $! >> launches; wait"}));
    // After reopening, the parent can receive the new prompt before the
    // child has finished reconciling the interrupted shell.
    Gateway::routed(if restart { 5 } else { 2 }, move |bytes| {
        let body: Value = serde_json::from_slice(bytes).unwrap();
        let (call, answer) = if is_child(&body) {
            (shell.take().map(|args| ("cmd", "shell", args)), "child-end")
        } else {
            (
                delegate.take().map(|args| ("job", "delegate", args)),
                "parent-end",
            )
        };
        Some(reply(format, call, answer))
    })
}

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pause(deadline: Instant, why: &str) {
    assert!(Instant::now() < deadline, "{why}");
    std::thread::sleep(Duration::from_millis(5));
}

impl App {
    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            pause(deadline, "psyche did not exit");
        }
    }

    fn running(&mut self, marker: &Path) -> (String, [u32; 3]) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let line = loop {
            if let Ok(line) = fs::read_to_string(marker)
                && line.ends_with('\n')
            {
                break line;
            }
            assert_eq!(self.0.try_wait().unwrap(), None, "psyche exited early");
            pause(deadline, "delegated shell did not start");
        };
        let (shell, sleep) = line.trim_end().split_once(' ').unwrap();
        let shell = shell.parse().unwrap();
        let sleep = sleep.parse().unwrap();
        let worker = parent(shell).unwrap();
        assert_eq!(parent(sleep), Some(shell));
        assert_eq!(parent(worker), Some(self.0.id()));
        let argv = fs::read(format!("/proc/{worker}/cmdline")).unwrap();
        assert!(argv.split(|b| *b == 0).any(|arg| arg == b"--confined"));
        (line, [worker, shell, sleep])
    }
}

fn parent(pid: u32) -> Option<u32> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("cannot inspect {pid}: {e}"),
    };
    let mut fields = stat.rsplit_once(") ").unwrap().1.split_whitespace();
    match fields.next().unwrap() {
        "Z" | "X" => None,
        _ => Some(fields.next().unwrap().parse().unwrap()),
    }
}

fn scene(format: Format, restart: bool) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let nested = work.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let marker = nested.join("launches");
    let gateway = gateway(format, restart);
    let run = |prompt: &str| {
        let mut cmd = std::env::var_os("PSYCHE_TEST_INSTALLED")
            .map(Command::new)
            .unwrap_or_else(support::binary);
        cmd.env_clear()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .env("PSYCHE_FORMAT", format.name())
            .args(["run", "--session", "parent", "--model", "fixture"])
            .args(["--engines", "none", "--allow", "all", prompt])
            .stdout(Stdio::piped());
        App(cmd.spawn().unwrap())
    };
    let mut app = run("initial-prompt");
    let (first, tree) = app.running(&marker);
    assert_eq!(gateway.requests().len(), 2);
    if restart {
        app.0.kill().unwrap();
        assert_eq!(app.wait().signal(), Some(9));
        let mut resumed = run("another-prompt");
        let status = resumed.wait();
        assert!(matches!(status.code(), Some(0 | 6 | 7)), "{status}");
        let answer = std::io::read_to_string(resumed.0.stdout.take().unwrap()).unwrap();
        assert!(answer.contains("parent-end"), "{answer}");
        let requests = gateway.requests();
        assert!(
            requests[2..]
                .iter()
                .any(|body| !is_child(body) && body.to_string().contains("another-prompt"))
        );
    } else {
        let sent = Command::new("kill")
            .arg("-TERM")
            .arg(app.0.id().to_string())
            .status()
            .unwrap();
        assert!(sent.success());
        assert_eq!(app.wait().code(), Some(143));
        assert_eq!(gateway.requests().len(), 2);
    }
    for pid in tree {
        assert_eq!(parent(pid), None, "process {pid} survived");
    }
    assert_eq!(fs::read_to_string(marker).unwrap(), first);
    let db = Sessions::at(root.path().join("sessions"));
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    };
    let journal = db.entries(&key).unwrap();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for item in &journal.items {
        match &item.event {
            Entry::ChildStarted(start) => starts.push(start),
            Entry::ChildSettled(end) => ends.push(end),
            _ => {}
        }
    }
    assert_eq!(starts.len(), 1);
    assert_eq!(ends.len(), 1);
    let start = starts[0];
    assert_eq!(start.call_id, "job");
    assert_eq!(ends[0].call_id, start.call_id);
    if !restart {
        assert_eq!(ends[0].how, ChildHow::Cut);
        assert!(matches!(
            &journal.items.last().unwrap().event,
            Entry::Ended { why, .. } if why == "Stopped"
        ));
    }
    assert_eq!(start.grant.tools, ["shell"]);
    assert_eq!(
        Path::new(&start.grant.folder),
        nested.canonicalize().unwrap()
    );
    let child = db.entries(&start.child).unwrap();
    assert_eq!(child.launches.len(), 1);
    assert!(
        matches!(&child.items[0].event, Entry::Opened(o) if o.parent == Some(start.first(&key)))
    );
}

#[test]
fn messages_reopens_without_relaunching_the_child_shell() {
    scene(Format::Messages, true);
}

#[test]
fn responses_reopens_without_relaunching_the_child_shell() {
    scene(Format::Responses, true);
}

#[test]
fn messages_parent_stop_ends_the_child_command_tree() {
    scene(Format::Messages, false);
}

#[test]
fn responses_parent_stop_ends_the_child_command_tree() {
    scene(Format::Responses, false);
}
