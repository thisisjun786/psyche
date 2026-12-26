// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![cfg(target_os = "linux")]

#[path = "support/process.rs"]
mod process;
mod support;

use process::parent;
use psyche_types::Format;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use support::Gateway;

fn messages(block: Value, stop: &str) -> String {
    [
        json!({"type":"message_start","message":{}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect()
}

fn responses(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn gateway(format: Format) -> Gateway {
    // A replay leaves a second line and exits without waiting on the gate.
    let args = json!({"command": concat!(
        "if [ -s started ]; then echo repeated >> started; exit 1; fi; ",
        "exec 3<gate; echo $$ $PPID >> started; read -r word <&3"
    )});
    Gateway::new(match format {
        Format::Messages => vec![
            messages(
                json!({"type":"tool_use","id":"cmd1","name":"shell","input":args}),
                "tool_use",
            ),
            messages(json!({"type":"text","text":"Orchard checked"}), "end_turn"),
        ],
        Format::Responses => vec![
            responses(json!({
                "type":"function_call","call_id":"cmd1","name":"shell","arguments":args.to_string()
            })),
            responses(json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"Orchard checked"}]
            })),
        ],
    })
}

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn child_reaped_between_stat_open_and_read_has_no_parent() {
    let mut child = App(Command::new("cat").stdin(Stdio::piped()).spawn().unwrap());
    let pid = child.0.id();
    let stat = fs::File::open(format!("/proc/{pid}/stat")).unwrap();
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let result = std::io::read_to_string(stat);
    assert_eq!(process::parent_from_stat(pid, result), None);
}

fn crash(mut app: App, work: &Path) -> (u32, String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let line = loop {
        if let Ok(line) = fs::read_to_string(work.join("started"))
            && line.ends_with('\n')
        {
            break line;
        }
        assert_eq!(app.0.try_wait().unwrap(), None, "psyche exited early");
        assert!(Instant::now() < deadline, "shell did not start");
        std::thread::yield_now();
    };
    let (shell, worker) = line.trim_end().split_once(' ').unwrap();
    let shell = shell.parse::<u32>().unwrap();
    let worker = worker.parse::<u32>().unwrap();
    assert!(worker > 1);
    assert_eq!(parent(shell), Some(worker));
    assert_eq!(parent(worker), Some(app.0.id()));
    assert_eq!(
        fs::read_link(format!("/proc/{worker}/cwd")).unwrap(),
        work.canonicalize().unwrap()
    );
    let binary = Path::new(env!("CARGO_BIN_EXE_psyche")).with_file_name("psyche-worker");
    assert_eq!(
        fs::read_link(format!("/proc/{worker}/exe")).unwrap(),
        binary.canonicalize().unwrap()
    );

    // Kill the app first so it cannot observe the worker's exit and record
    // a result. Target just these two PIDs, leaving the gated shell alive.
    let status = Command::new("kill")
        .arg("-KILL")
        .arg(app.0.id().to_string())
        .arg(worker.to_string())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(app.0.wait().unwrap().signal(), Some(9));
    while parent(shell).expect("shell did not survive") == worker {
        assert!(Instant::now() < deadline, "worker did not exit");
        std::thread::yield_now();
    }
    (shell, line)
}

fn reopen(format: Format) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let status = Command::new("mkfifo")
        .current_dir(&work)
        .arg("gate")
        .status()
        .unwrap();
    assert!(status.success());
    // Closing the only writer also unblocks the shell on assertion failure.
    let gate = OpenOptions::new()
        .read(true)
        .write(true)
        .open(work.join("gate"))
        .unwrap();
    let gateway = gateway(format);
    let run = |prompt: &str| {
        let mut cmd = support::binary();
        cmd.current_dir(&work)
            .env("PSYCHE_HOME", root.path().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", format.name())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["run", "--session", "orchard", "--model", "fixture"])
            .args(["--allow", "shell", prompt]);
        cmd
    };
    let (shell, first) = crash(App(run("Check trees").spawn().unwrap()), &work);
    let output = run("Count pears").output().unwrap();
    assert!(matches!(output.status.code(), Some(6 | 7)), "{output:?}");
    // A listed descendant is guarded, never signalled by PID.
    assert!(parent(shell).is_some());
    drop(gate);
    let deadline = Instant::now() + Duration::from_secs(5);
    while parent(shell).is_some() {
        assert!(Instant::now() < deadline, "surviving shell still running");
        std::thread::yield_now();
    }
    assert_eq!(fs::read_to_string(work.join("started")).unwrap(), first);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "Orchard checked"
    );

    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    let body = &requests[1];
    let result = match format {
        Format::Responses => body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["type"] == "function_call_output" && v["call_id"] == "cmd1"),
        Format::Messages => body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .any(|v| v["type"] == "tool_result" && v["tool_use_id"] == "cmd1"),
    };
    assert!(result, "missing shell result: {body}");
    for words in ["Check trees", "Count pears"] {
        assert_eq!(body.to_string().matches(words).count(), 1, "{body}");
    }
}

#[test]
fn responses_reopens_with_only_the_shell_alive() {
    reopen(Format::Responses);
}

#[test]
fn messages_reopens_with_only_the_shell_alive() {
    reopen(Format::Messages);
}
