// SPDX-License-Identifier: AGPL-3.0-only
mod support;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn shell() -> String {
    let args = json!({"command":"sleep 30 & echo $$ $! > running; wait"});
    [
        json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"test-opus","stop_reason":null,"usage":{"input_tokens":5,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool_1","name":"shell","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":args.to_string()}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ].into_iter().map(|v|format!("event: {}\ndata: {v}\n\n",v["type"].as_str().unwrap())).collect()
}

fn signal(pid: u32, name: &str) -> bool {
    Command::new("kill")
        .arg(name)
        .arg(pid.to_string())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn scene(mode: &str, name: &str, exit: i32) {
    let gateway = support::Gateway::new(vec![shell()]);
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let records = root.path().join("records");
    std::fs::create_dir(&work).unwrap();
    let mut cmd = support::binary();
    cmd.current_dir(&work)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "test-only-auth")
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_BACKGROUND_TOKENS", "0")
        .env("PSYCHE_FORMAT", "anthropic-messages")
        .env("PSYCHE_MODEL", "test-opus")
        .arg(mode)
        .arg("--sessions")
        .arg(&records)
        .args(["--session", "signals"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if mode == "run" {
        cmd.args(["--allow", "shell", "start"]);
    }
    let mut child = cmd.spawn().unwrap();
    let input = child.stdin.as_mut().unwrap();
    if mode != "run" {
        let mut output = BufReader::new(child.stdout.take().unwrap());
        if mode == "rpc" {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            writeln!(input, "{}", json!({"type":"prompt","id":1,"text":"start"})).unwrap();
        } else {
            writeln!(input, "start").unwrap();
        }
        for line in (&mut output).lines() {
            let line = line.unwrap();
            if mode == "chat" && line.contains("Permission requested") {
                writeln!(input, "/yes").unwrap();
                break;
            }
            if mode == "rpc" {
                let v: Value = serde_json::from_str(&line).unwrap();
                if v["type"] == "permission" {
                    writeln!(input,"{}",json!({"type":"decision","id":2,"run":v["run"],"act":v["act"],"revision":v["revision"],"permission":v["permission"],"allow":true})).unwrap();
                    break;
                }
            }
        }
        child.stdout = Some(output.into_inner());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let pids = loop {
        if let Ok(text) = std::fs::read_to_string(work.join("running"))
            && text.ends_with('\n')
        {
            break text
                .split_whitespace()
                .map(|p| p.parse::<u32>().unwrap())
                .collect::<Vec<_>>();
        }
        assert!(
            child.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "shell did not start"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|p| signal(*p, "-0")));
    assert!(signal(child.id(), name));
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "signal did not stop application");
        std::thread::sleep(Duration::from_millis(5));
    };
    let alive: Vec<_> = pids.into_iter().filter(|p| signal(*p, "-0")).collect();
    for pid in &alive {
        signal(*pid, "-KILL");
    }
    assert!(
        alive.is_empty(),
        "{mode} {name} left {alive:?} after {status}"
    );
    assert_eq!(status.code(), Some(exit));
    assert_eq!(gateway.requests().len(), 1);
    let owner = psys_types::Owner::new("psyche", "local", "core").unwrap();
    let rows = psys_session_journal::Sessions::at(records)
        .list(&owner)
        .unwrap();
    assert_eq!(rows[0].ended.as_deref(), Some("Stopped"));
}

#[test]
fn signals_stop_the_real_shell_before_exit() {
    for mode in ["run", "chat", "rpc"] {
        scene(mode, "-INT", 130);
        scene(mode, "-TERM", 143);
    }
}
