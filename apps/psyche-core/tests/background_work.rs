// SPDX-License-Identifier: AGPL-3.0-only
//! Commands in the background as installed, with real processes. Every reply is
//! scripted.
#![cfg(unix)]
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::{fs, thread};
use support::Gateway;

/// The shell ignores a polite end, and so does its own job.
const SERVE: &str = "echo $$ >> pids; sleep 300 & echo $! >> pids; \
    echo ready; echo up > up; trap '' TERM; while :; do sleep 1; done";

struct Scene {
    home: tempfile::TempDir,
    work: PathBuf,
}

fn wait<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

impl Scene {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().canonicalize().unwrap().join("work");
        fs::create_dir_all(&work).unwrap();
        Self { home, work }
    }

    fn rpc(&self, gateway: &Gateway) -> Rpc {
        let mut command = support::binary();
        command
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .current_dir(&self.work)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_MODEL", "fixture")
            .env("PSYCHE_ENGINES", "none")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", "job"]);
        let rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        rpc
    }

    /// The processes of [`SERVE`] once all of them run.
    fn pids(&self) -> Vec<i32> {
        wait("the command did not start", || {
            self.work.join("up").exists().then_some(())
        });
        let pids = fs::read_to_string(self.work.join("pids")).unwrap();
        pids.lines().map(|line| line.parse().unwrap()).collect()
    }
}

fn gone(pids: &[i32]) {
    for &pid in pids {
        wait("a process survived", || {
            let pid = rustix::process::Pid::from_raw(pid).unwrap();
            rustix::process::test_kill_process(pid)
                .is_err()
                .then_some(())
        });
    }
}

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn shell(command: &str) -> String {
    call(
        "serve",
        "shell",
        json!({"command": command, "background": true}),
    )
}

fn answer() -> String {
    reply(Format::Responses, None)
}

#[test]
fn a_command_goes_on_after_its_turn_and_ends_with_the_session() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![shell(SERVE), answer()]);
    let mut rpc = scene.rpc(&gateway);
    rpc.prompt("Serve it.");
    rpc.until("done");
    let pids = scene.pids();
    assert_eq!(pids.len(), 2);
    for pid in &pids {
        let pid = rustix::process::Pid::from_raw(*pid).unwrap();
        rustix::process::test_kill_process(pid).unwrap();
    }
    rpc.finish(0);
    gone(&pids);
}

#[test]
fn a_command_does_not_outlive_a_host_that_was_killed() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![shell(SERVE), answer()]);
    let mut rpc = scene.rpc(&gateway);
    rpc.prompt("Serve it.");
    rpc.until("done");
    let pids = scene.pids();
    rpc.kill();
    gone(&pids);

    // The next opening finds nothing to stop and tells what is uncertain.
    let gateway = Gateway::new(vec![answer()]);
    let mut rpc = scene.rpc(&gateway);
    rpc.prompt("Is it up?");
    rpc.until("done");
    let request = gateway.requests()[0].to_string();
    assert!(request.contains("its outcome is unknown"), "{request}");
    rpc.finish(0);
}

#[test]
fn the_person_hears_of_the_end_and_the_model_can_read_it() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        shell("while ! test -e go; do sleep 0.05; done; echo built; exit 3"),
        // The folder is free for other work meanwhile.
        call("save", "write", json!({"path":"note","content":"x"})),
        answer(),
        call("look", "task_output", json!({})),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    rpc.prompt("Build it.");
    rpc.until("done");
    assert!(scene.work.join("note").exists());
    fs::write(scene.work.join("go"), "").unwrap();
    let ended = rpc.until("task_ended");
    assert_eq!(ended["outcome"], "failed");
    let task = ended["task"].as_str().unwrap();
    rpc.send(json!({"type":"prompt","id":2,"text":"And?"}));
    rpc.until("accepted");
    rpc.until("done");
    let requests = gateway.requests();
    let told = requests[3].to_string();
    assert!(
        told.contains(&format!("Background {task} failed after")),
        "{told}"
    );
    let listed = requests[4].to_string();
    assert!(listed.contains(&format!("{task} shell `while")), "{listed}");
    // Every request offers the same tools.
    assert!(
        requests
            .iter()
            .all(|request| request["tools"] == requests[0]["tools"])
    );
    rpc.finish(0);
}
