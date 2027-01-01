// SPDX-License-Identifier: AGPL-3.0-only
//! A hub and a worker as two `psyche` processes with separate settings.
mod support;

use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use support::Gateway;

const KEY: &str = "sk-provider-key-9f3kd02mfkq81";

fn reply() -> String {
    let event = json!({"type":"response.completed","response":{
        "output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"ALL DONE"}]}],
        "usage":{"input_tokens":12,"output_tokens":5}}});
    format!("data: {event}\n\n")
}

struct Hub {
    process: Child,
    url: String,
    root: tempfile::TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn hub_command(home: &Path, provider: &str) -> Command {
    let offered = json!({"api":{"research":{"url":provider,
        "wire_format":"openai-responses","api_key_env":"PSYCHE_KEY_RESEARCH"}}});
    let mut command = support::binary();
    command
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_HUB", offered.to_string())
        .env("PSYCHE_KEY_RESEARCH", KEY)
        .arg("hub");
    command
}

impl Hub {
    fn start(provider: &Gateway) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut process = hub_command(&root.path().join("hub"), &provider.base_url())
            .args(["serve", "--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = line.trim().strip_prefix("hub ready at ").expect("ready");
        Self {
            url: url.to_owned(),
            process,
            root,
        }
    }

    fn command(&self) -> Command {
        hub_command(&self.root.path().join("hub"), "http://127.0.0.1:9")
    }

    fn token(&self) -> String {
        let made = self
            .command()
            .args(["token", "--worker", "build", "--run", "r1"])
            .args(["--model", "fixture", "--account", "research"])
            .output()
            .unwrap();
        assert!(made.status.success());
        let token = text(&made.stdout);
        assert!(!text(&made.stderr).contains(token.trim()));
        token.trim().to_owned()
    }

    fn worker(&self, token: &str, more: &[(&str, &str)]) -> Output {
        let work = self.root.path().join("work");
        fs::create_dir_all(&work).unwrap();
        support::binary()
            .current_dir(work)
            .env("PSYCHE_HOME", self.root.path().join("worker"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_GATEWAY", "hub")
            .env("ICARUS_BASE_URL", &self.url)
            .env("ICARUS_API_KEY", token)
            .envs(more.iter().copied())
            .args(["run", "--model", "fixture", "Hello"])
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// All files below a folder as one text.
fn stored(folder: &Path) -> String {
    let mut all = String::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all += &stored(&path);
        } else {
            let mut bytes = Vec::new();
            fs::File::open(&path)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            all += &String::from_utf8_lossy(&bytes);
        }
    }
    all
}

#[test]
fn a_worker_answers_through_the_hub_and_never_through_a_proxy() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let taken = Arc::new(AtomicUsize::new(0));
    let count = taken.clone();
    std::thread::spawn(move || {
        for connection in proxy.incoming() {
            count.fetch_add(1, SeqCst);
            drop(connection);
        }
    });
    let provider = Gateway::new(vec![reply()]);
    let hub = Hub::start(&provider);
    let token = hub.token();
    let proxies = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "ALL_PROXY"];
    let proxies = proxies.map(|name| (name, address.as_str()));
    let ran = hub.worker(&token, &proxies);
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    assert!(text(&ran.stdout).contains("ALL DONE"));
    assert_eq!(taken.load(SeqCst), 0);
    assert_eq!(provider.requests().len(), 1);

    let worker = stored(&hub.root.path().join("worker"));
    assert!(worker.contains("ALL DONE") && !worker.contains(KEY));
    let kept = stored(&hub.root.path().join("hub"));
    for secret in [KEY, "ALL DONE", &token] {
        assert!(!worker.contains(&token) && !kept.contains(secret));
    }

    let status = text(&hub.command().arg("status").output().unwrap().stdout);
    assert!(status.contains("build/r1"), "{status}");
    assert!(status.contains("  17 tokens  "), "{status}");
    // Only a cap that the owner sets shows one.
    let capped = ["token", "--worker", "gpu", "--run", "r1", "--budget", "50"];
    let capped = hub
        .command()
        .args(capped)
        .args(["--model", "fixture", "--account", "research"])
        .output()
        .unwrap();
    assert!(capped.status.success());
    let both = text(&hub.command().arg("status").output().unwrap().stdout);
    assert!(both.contains("  0 of 50 tokens  "), "{both}");
    let id = status.split_whitespace().next().unwrap();
    let revoked = hub.command().args(["revoke", id]).output().unwrap();
    assert!(revoked.status.success());
    let refused = hub.worker(&token, &[]);
    assert!(!refused.status.success());
    assert!(text(&refused.stderr).contains("revoked"));
    assert_eq!(provider.requests().len(), 1);
}

#[test]
fn a_hub_stops_on_request_and_refuses_what_its_settings_do_not_allow() {
    let provider = Gateway::new(vec![]);
    let mut hub = Hub::start(&provider);
    let pid = hub.process.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().unwrap().success());
    let mut code = None;
    for _ in 0..200 {
        code = hub.process.try_wait().unwrap();
        if code.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(code.unwrap().code(), Some(143));

    for (args, code, why) in [
        (&["serve", "--bind", "0.0.0.0"][..], 3, "--every-interface"),
        (&["serve", "--bind", "8.8.8.8"], 3, "public"),
        (&["serve", "--port", "1"], 2, "unknown option"),
        (&["token", "--worker", "build"], 2, "--run"),
        (
            &[
                "token",
                "--worker",
                "w",
                "--run",
                "r",
                "--model",
                "m",
                "--account",
                "claude/work",
            ],
            3,
            "offers only research",
        ),
        (&["revoke", "00000000"], 1, "exactly one token"),
        (&[], 2, "serve, token, revoke or status"),
    ] {
        let refused = hub.command().args(args).output().unwrap();
        assert_eq!(refused.status.code(), Some(code), "{args:?}");
        assert!(text(&refused.stderr).contains(why), "{args:?}");
        assert!(refused.stdout.is_empty());
    }
    let help = support::binary().args(["hub", "--help"]).output().unwrap();
    assert!(help.status.success() && text(&help.stdout).contains("psyche hub token"));
}
