// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche fleet` and `psyche worker` as separate programs, each with a home of
//! its own as on separate computers.
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn psyche(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    command
        .env("PSYCHE_HOME", home)
        .env("ICARUS_API_KEY", "never-in-a-job")
        .env("ORDINARY", "kept");
    command
}

fn done(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{command:?}: {said}");
    String::from_utf8(output.stdout).unwrap()
}

/// A program that goes on until the test ends it.
struct Running(Child, String);

impl Running {
    /// Wait for its first line, which says that it is ready.
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        output.read_line(&mut line).unwrap();
        Self(child, line.trim().to_owned())
    }

    fn end(mut self) {
        let pid = rustix::process::Pid::from_child(&self.0);
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Site {
    root: tempfile::TempDir,
}

impl Site {
    fn hub(&self, args: &[&str]) -> String {
        done(
            psyche(&self.root.path().join("hub"))
                .arg("fleet")
                .args(args),
        )
    }

    fn job(&self, id: &str) -> Value {
        serde_json::from_str(&self.hub(&["job", id])).unwrap()
    }

    fn wait_for(&self, id: &str, state: &str) -> Value {
        let start = Instant::now();
        loop {
            let job = self.job(id);
            if job["state"] == state {
                return job;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{state}: {job}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn join(&self, name: &str, address: &str, options: &[&str]) -> std::path::PathBuf {
        let home = self.root.path().join(name);
        let invited = self.hub(&[&["invite", "--name", name], options].concat());
        let token = invited.lines().last().unwrap();
        let mut join = psyche(&home)
            .args(["worker", "join", address])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(join.stdin.take().unwrap(), "{token}").unwrap();
        assert!(join.wait().unwrap().success());
        home
    }
}

#[test]
fn two_computers_join_a_hub_work_for_it_and_stop() {
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    let home = site.root.path().join("hub");
    let serve = ["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"];
    let hub = Running::start(psyche(&home).args(serve));
    let address = hub.1.strip_prefix("listening on ").unwrap();
    let address = format!("https://{address}");
    let plain = site.join("plain", &address, &[]);
    let builder = site.join("builder", &address, &["--label", "role=build"]);
    let workers =
        [&plain, &builder].map(|home| Running::start(psyche(home).args(["worker", "run"])));

    let script = "echo \"${ICARUS_API_KEY-hidden} $ORDINARY\"";
    let assign = ["assign", "--id", "build", "--label", "role=build", "--"];
    site.hub(&[&assign[..], &["sh", "-c", script]].concat());
    let job = site.wait_for("build", "succeeded");
    assert_eq!(job["result"]["stdout"], "hidden kept\n");
    let nodes = site.hub(&["nodes", "--jsonl"]);
    let nodes: Vec<Value> = nodes
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let named = |name| nodes.iter().find(|node| node["name"] == name).unwrap();
    assert_eq!(job["runs"]["1"]["node"], named("builder")["id"]);

    let pid = site.root.path().join("pid");
    let script = format!("echo $$ > {}; sleep 600", pid.display());
    site.hub(&[
        "assign", "--id", "long", "--node", "plain", "--", "sh", "-c", &script,
    ]);
    let start = Instant::now();
    while !fs::read_to_string(&pid).is_ok_and(|text| text.ends_with('\n')) {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(site.hub(&["stop", "long"]), "stopping\n");
    site.wait_for("long", "stopped");
    let pid = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    assert!(rustix::process::test_kill_process(pid).is_err());

    // A removed computer ends by itself and cannot come back with its key.
    site.hub(&["revoke", "plain"]);
    let [mut gone, stays] = workers;
    assert_eq!(gone.0.wait().unwrap().code(), Some(1));
    let again = psyche(&plain).args(["worker", "run"]).output().unwrap();
    let said = String::from_utf8(again.stderr).unwrap();
    assert!(said.contains("removed from the hub"), "{said}");
    stays.end();
    hub.end();
}

#[test]
fn one_computer_needs_no_setup() {
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    // The job waits in the file until the hub starts.
    let id = site.hub(&["assign", "--", "echo", "alone"]);
    let home = site.root.path().join("hub");
    let hub = Running::start(psyche(&home).args(["fleet", "serve", "--listen", "127.0.0.1:0"]));
    let job = site.wait_for(id.trim(), "succeeded");
    assert_eq!(job["result"]["stdout"], "alone\n");
    let second = psyche(&home).args(["fleet", "serve"]).output().unwrap();
    assert!(!second.status.success());
    hub.end();
}

#[test]
fn a_wrong_command_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    for (args, code) in [
        (&["fleet", "fly"][..], 2),
        (&["fleet", "assign", "--outward"], 2),
        (&["fleet", "invite", "--minutes", "none"], 2),
        (&["fleet", "invite", "extra"], 2),
        (&["fleet", "revoke", "nobody"], 1),
        (&["fleet", "stop", "nothing"], 1),
        (&["worker", "join", "ftp://hub"], 2),
        (&["worker", "run"], 3),
    ] {
        let output = psyche(root.path()).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
    }
    let site = Site { root };
    fs::rename(
        site.root.path().join("fleet"),
        site.root.path().join("moved"),
    )
    .unwrap();
    assert_eq!(site.hub(&["nodes"]), "");
}
