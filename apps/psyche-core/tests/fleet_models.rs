// SPDX-License-Identifier: AGPL-3.0-only
//! One `psyche fleet serve` gives out jobs and answers their model calls. Each
//! computer is a folder of its own, and the provider is scripted.
mod support;

use psys_fleet::{key::Token, tunnel::Tunnel};
use psys_model::relay::HubConnection;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use support::Gateway;

const KEY: &str = "sk-provider-key-9f3kd02mfkq81";
const LONG: Duration = Duration::from_secs(40);

fn reply() -> String {
    let event = json!({"type":"response.completed","response":{
        "output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"ALL DONE"}]}],
        "usage":{"input_tokens":12,"output_tokens":5}}});
    format!("data: {event}\n\n")
}

fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < LONG, "never: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Running(Child, String);

impl Running {
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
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
    offered: String,
}

impl Site {
    fn new(provider: &str) -> Self {
        let offered = json!({"api":{"research":{"url":provider,
            "wire_format":"openai-responses","api_key_env":"PSYCHE_KEY_RESEARCH"}}});
        Self {
            root: tempfile::tempdir().unwrap(),
            offered: offered.to_string(),
        }
    }

    fn home(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn psyche(&self, home: &str) -> Command {
        let mut command = support::binary();
        command
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.home(home));
        command
    }

    fn hub(&self) -> Command {
        let mut command = self.psyche("hub");
        command
            .env("PSYCHE_HUB", &self.offered)
            .env("PSYCHE_KEY_RESEARCH", KEY);
        command
    }

    fn serve(&self, more: &[&str]) -> (Running, String) {
        let mut command = self.hub();
        command.args(["fleet", "serve", "--listen", "127.0.0.1:0"]);
        let hub = Running::start(command.args(more));
        let address = hub.1.strip_prefix("listening on ").unwrap();
        let address = format!("https://{address}");
        (hub, address)
    }

    fn fleet(&self, args: &[&str]) -> String {
        let output = self.hub().arg("fleet").args(args).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{args:?}: {said}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Invite a computer, let it join and start it.
    fn worker(&self, name: &str, address: &str) -> (Running, Token) {
        let invited = self.fleet(&["invite", "--name", name]);
        let token = invited.lines().last().unwrap();
        let mut join = self.psyche(name);
        let mut join = join
            .args(["worker", "join", address])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        writeln!(join.stdin.take().unwrap(), "{token}").unwrap();
        assert!(join.wait().unwrap().success());
        let worker = Running::start(self.psyche(name).args(["worker", "run"]));
        (worker, Token::parse(token).unwrap())
    }

    fn assign(&self, id: &str, program: &[&str]) {
        let lent = ["--model", "fixture", "--account", "research", "--"];
        self.fleet(&[&["assign", "--id", id], &lent[..], program].concat());
    }

    /// A job that answers with a model. Only its home and engines are set.
    fn ask(&self, id: &str) {
        let work = self.home("work");
        fs::create_dir_all(&work).unwrap();
        let home = format!("PSYCHE_HOME={}", self.home("agent").display());
        let program = env!("CARGO_BIN_EXE_psyche");
        let chosen = ["PSYCHE_ENGINES=none", "PSYCHE_PRESET=companion"];
        let dir = work.to_str().unwrap();
        let lent = ["--model", "fixture", "--account", "research", "--"];
        let run = ["env", &home, chosen[0], chosen[1], program, "run", "Hello"];
        self.fleet(&[&["assign", "--id", id, "--dir", dir], &lent[..], &run].concat());
    }

    /// A job that writes down its pass and then waits.
    fn hold(&self, id: &str) -> String {
        let file = self.home(id);
        let script = format!("echo $ICARUS_API_KEY > {}; sleep 600", file.display());
        self.assign(id, &["sh", "-c", &script]);
        until("the pass", || {
            let pass = fs::read_to_string(&file).ok()?;
            pass.strip_suffix('\n').map(str::to_owned)
        })
    }

    fn job(&self, id: &str) -> Value {
        serde_json::from_str(&self.fleet(&["job", id])).unwrap()
    }

    fn wait_for(&self, id: &str, state: &str) -> Value {
        until(&format!("{id} {state}"), || {
            let job = self.job(id);
            let failed = job["state"] == "failed" && state != "failed";
            assert!(!failed, "{job:#}");
            (job["state"] == state).then_some(job)
        })
    }
}

fn stored(folder: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(stored(&path));
        } else if path.is_file() {
            all.extend(fs::read(path).unwrap());
        }
    }
    all
}

fn holds(all: &[u8], text: &str) -> bool {
    all.windows(text.len()).any(|part| part == text.as_bytes())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_invitation_brings_jobs_and_models_and_both_end_together() {
    let provider = Gateway::new(vec![reply()]);
    let site = Site::new(&provider.base_url());
    let (hub, address) = site.serve(&["--no-local"]);
    let (worker, token) = site.worker("builder", &address);

    site.ask("ask");
    let job = site.wait_for("ask", "succeeded");
    let said = job["result"]["stdout"].as_str().unwrap();
    assert!(said.contains("ALL DONE"), "{job:#}");
    assert_eq!(job["runs"]["1"]["model_tokens"], 17);
    assert_eq!(provider.requests().len(), 1);

    // Ask the hub itself, because a removed worker closes its own way to it.
    let way = Tunnel::open(&address, token.pin.as_ref()).await.unwrap();
    let allowed = async |pass: &str| {
        let connection = HubConnection {
            url: way.url().to_owned(),
            token: pass.to_owned(),
            authority: None,
        };
        let routes = connection.routes().await;
        routes
            .map(|routes| routes[0].name.clone())
            .map_err(|why| format!("{why:?}"))
    };
    let ended = async |pass: &str| {
        let start = Instant::now();
        loop {
            match allowed(pass).await {
                Err(why) => break assert!(why.contains("revoked"), "{why}"),
                Ok(_) => assert!(start.elapsed() < LONG),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    // A new key ends the access, and the work goes on.
    let first = site.hold("first");
    assert_eq!(allowed(&first).await.unwrap(), "research");
    site.fleet(&["rotate", "builder"]);
    ended(&first).await;
    assert_eq!(site.job("first")["state"], "running");

    // So does a stop, before anything is confirmed.
    site.fleet(&["stop", "first"]);
    site.wait_for("first", "stopped");
    let second = site.hold("second");
    assert_eq!(allowed(&second).await.unwrap(), "research");
    site.fleet(&["stop", "second"]);
    assert!(allowed(&second).await.is_err());
    site.wait_for("second", "stopped");

    // A removed computer is refused with the very next call.
    let third = site.hold("third");
    assert_eq!(allowed(&third).await.unwrap(), "research");
    site.fleet(&["revoke", "builder"]);
    assert!(allowed(&third).await.unwrap_err().contains("revoked"));
    drop(worker);

    // No key of the provider and no pass reached a disk of the worker, and the
    // hub keeps no pass either.
    let kept = [stored(&site.home("builder")), stored(&site.home("agent"))];
    for secret in [KEY, &first, &second, &third] {
        assert!(kept.iter().all(|kept| !holds(kept, secret)));
        assert!(!holds(&stored(&site.home("hub")), secret));
    }
    hub.end();
}

/// A provider that never answers and tells when a caller arrives and leaves.
fn silent() -> (String, mpsc::Receiver<&'static str>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while input.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n"
            );
            let _ = tell.send("asked");
            let _ = input.read_to_end(&mut Vec::new());
            let _ = tell.send("left");
        }
    });
    (url, told)
}

#[test]
fn a_running_answer_ends_with_the_key_and_with_the_hub() {
    let (provider, told) = silent();
    let site = Site::new(&provider);
    let (hub, address) = site.serve(&["--no-local"]);
    let (worker, _) = site.worker("builder", &address);
    let heard = |what| assert_eq!(told.recv_timeout(LONG), Ok(what));

    site.ask("cut");
    heard("asked");
    site.fleet(&["rotate", "builder"]);
    heard("left");
    site.wait_for("cut", "failed");

    site.ask("last");
    heard("asked");
    hub.end();
    heard("left");
    let address = address.strip_prefix("https://").unwrap();
    assert!(TcpStream::connect(address).is_err());
    // Every call has a receipt with an end.
    let receipts = fs::read_to_string(site.home("hub").join("fleet/models/attempts.jsonl"));
    let receipts = receipts.unwrap();
    assert_eq!(receipts.matches("\"state\":\"interrupted\"").count(), 2);
    worker.end();
}

#[test]
fn the_hubs_own_computer_needs_no_invitation_for_models() {
    let provider = Gateway::new(vec![reply()]);
    let site = Site::new(&provider.base_url());
    let (hub, _) = site.serve(&[]);
    // The command for other programs still runs beside it.
    let mut alone = site.hub();
    let alone = Running::start(alone.args(["hub", "serve", "--bind", "127.0.0.1:0"]));
    assert!(alone.1.starts_with("hub ready at http://"), "{}", alone.1);
    site.ask("ask");
    let job = site.wait_for("ask", "succeeded");
    assert!(
        job["result"]["stdout"]
            .as_str()
            .unwrap()
            .contains("ALL DONE")
    );
    // A job that named no model gets nothing of this.
    let script = "echo \"${ICARUS_API_KEY-none} ${PSYCHE_GATEWAY-none}\"";
    site.fleet(&["assign", "--id", "plain", "--", "sh", "-c", script]);
    let job = site.wait_for("plain", "succeeded");
    assert_eq!(job["result"]["stdout"], "none none\n");
    hub.end();
}

#[test]
fn a_hub_without_models_still_gives_out_jobs() {
    let mut site = Site::new("http://127.0.0.1:9");
    for args in [
        &["assign", "--model", "m", "--", "true"][..],
        &["assign", "--account", "research", "--", "true"],
        &["assign", "--budget", "5", "--", "true"],
        &[
            "assign",
            "--id",
            "a b",
            "--model",
            "m",
            "--account",
            "research",
            "--",
            "true",
        ],
    ] {
        let refused = site.hub().arg("fleet").args(args).output().unwrap();
        assert_eq!(refused.status.code(), Some(2), "{args:?}");
    }
    let unknown = ["assign", "--model", "m", "--account", "typo", "--", "true"];
    let refused = site.hub().arg("fleet").args(unknown).output().unwrap();
    assert_eq!(refused.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("offers only research"));

    for (id, offered, more) in [
        ("off", site.offered.clone(), &["--no-models"][..]),
        ("broken", "{}".into(), &[]),
    ] {
        site.assign(id, &["true"]);
        let good = std::mem::replace(&mut site.offered, offered);
        let (hub, _) = site.serve(more);
        site.offered = good;
        let job = site.wait_for(id, "failed");
        let why = job["result"]["error"].as_str().unwrap();
        assert!(why.contains("does not lend research"), "{why}");
        let plain = format!("{id}-plain");
        site.fleet(&["assign", "--id", &plain, "--", "true"]);
        site.wait_for(&plain, "succeeded");
        hub.end();
    }
}
