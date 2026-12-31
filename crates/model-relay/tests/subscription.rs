// SPDX-License-Identifier: AGPL-3.0-only
//! Workers that use the owner's subscription through a scripted `claude`
//! client. Nothing here signs in or reaches a provider.
#![cfg(unix)]
mod support;

use psys_model::{Gateway, Provider, SignIn, Subscription};
use psys_model_relay::{Grant, Limits, Upstream};
use psys_outlets::{
    Cancel,
    model::{ModelError, Piece, Stop},
};
use psys_types::{Block, ConversationItem, Role};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path, sync::Arc};
use support::{Hub, Now, Worker, eventually};

const MODEL: &str = "claude-opus-5-6";
const LIMITS: Limits = Limits {
    per_account: 1,
    clients: 8,
};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new(accounts: &Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let script = json!({"accounts": accounts});
        std::fs::write(root.path().join("script.json"), script.to_string()).unwrap();
        let client = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../model/tests/fixtures/claude_cli.py"
        );
        let (program, folder) = (root.path().join("claude"), root.path().display());
        let text = format!("#!/bin/sh\nexec python3 -I '{client}' '{folder}' \"$@\"\n");
        std::fs::write(&program, text).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn state(&self) -> std::path::PathBuf {
        self.0.path().join("hub")
    }

    fn route(&self, accounts: &[&str], shared: &[&str]) -> Upstream {
        let sign_in = |name: &&str| SignIn {
            account: (*name).into(),
            directory: Some(self.0.path().join(name)),
            managed: false,
        };
        let settings = Subscription {
            provider: Provider::Claude,
            sign_ins: accounts.iter().map(sign_in).collect(),
            pin: None,
            order: accounts.iter().map(|&name| name.into()).collect(),
            program: Some(self.0.path().join("claude")),
            state: Some(self.0.path().join("limits")),
            oauth: None,
            cutoff: Default::default(),
        };
        let gateway =
            Gateway::open_subscription(&settings, String::new(), Arc::new(Now), |_| {}).unwrap();
        let shared: Vec<_> = shared.iter().map(|&name| name.to_owned()).collect();
        Upstream::subscription("claude", gateway, &shared)
    }

    async fn hub(&self, accounts: &[&str], limits: Limits) -> Hub {
        Hub::start(&self.state(), vec![self.route(accounts, accounts)], limits).await
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.0.path().join("log.jsonl")).unwrap_or_default();
        let entries = text.lines().map(serde_json::from_str::<Value>);
        entries
            .map(Result::unwrap)
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }

    /// The accounts of every request that reached the provider, in order.
    fn asked(&self) -> Vec<String> {
        let requests = self.log("request");
        requests
            .iter()
            .map(|entry| entry["account"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn grant(worker: &str, accounts: &[&str]) -> Grant {
    Grant {
        models: vec![MODEL.into()],
        ..support::grant(worker, accounts)
    }
}

fn text() -> Value {
    json!({"content":[{"type":"text","text":"Hello"}],"stop":"end_turn"})
}

fn hang() -> Value {
    json!({"hang":true})
}

fn failed() -> Value {
    json!({"error":{"api_error_status":500}})
}

fn limited() -> Value {
    json!({"limits":{"status":"rejected","resetsAt":4_102_444_800_u64,
        "rateLimitType":"five_hour","overageStatus":"rejected","isUsingOverage":false},
        "error":{"api_error_status":429,"api_error":"usage_limit_reached",
        "api_error_type":"rate_limit_error"}})
}

fn alive(pid: &Value) -> bool {
    // A process that ended but was not collected yet still has a folder.
    let state = std::fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat"));
    if cfg!(target_os = "linux") {
        return state.is_ok_and(|text| !text.contains(") Z "));
    }
    let look = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status();
    look.is_ok_and(|status| status.success())
}

#[tokio::test]
async fn a_subscription_serves_no_worker_until_its_owner_turns_the_account_on() {
    let fixture = Fixture::new(&json!({"work":{"replies":[text()]},"home":{"replies":[]}}));
    let off = Hub::start(
        &fixture.state(),
        vec![fixture.route(&["work"], &[])],
        LIMITS,
    )
    .await;
    let issued = off.issue(grant("build", &["claude/work"]));
    let connection = off.connection(&issued.token);
    assert_eq!(connection.routes().await.unwrap(), []);
    off.stop().await;

    let routes = vec![fixture.route(&["home", "work"], &["work"])];
    let hub = Hub::start(&fixture.state(), routes, LIMITS).await;
    let private = hub.issue(grant("gpu", &["claude/home"]));
    let private = hub.connection(&private.token);
    assert_eq!(private.routes().await.unwrap(), []);
    // The account that is on comes with no way to reach the other one.
    let worker = hub
        .worker(grant("build", &["claude/home", "claude/work"]))
        .await;
    assert_eq!(worker.route.accounts, ["work"]);
    let sent = support::http()
        .post(format!("{}/riya/v1/attempts", hub.url))
        .bearer_auth(&private.token)
        .body(serde_json::to_vec(&worker.attempt("attempt-1")).unwrap());
    assert_eq!(sent.send().await.unwrap().status(), 403);
    assert!(fixture.log("launch").is_empty());
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert_eq!(fixture.asked(), ["work"]);
    hub.stop().await;
}

#[tokio::test]
async fn two_workers_keep_their_own_accounts_and_one_account_takes_one_request() {
    let replies = || json!({"replies":[hang(), text(), text()]});
    let fixture = Fixture::new(&json!({"one":replies(),"two":replies()}));
    let hub = fixture.hub(&["one", "two"], LIMITS).await;
    let accounts = ["claude/one", "claude/two"];
    let build = hub.worker(grant("build", &accounts)).await;
    let gpu = hub.worker(grant("gpu", &accounts)).await;

    // Both start at once. The second one finds the first account taken.
    let first = build
        .post(&build.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the first request", || fixture.asked() == ["one"]).await;
    let second = gpu.post(&gpu.attempt("attempt-1")).send().await.unwrap();
    eventually("the second request", || fixture.asked() == ["one", "two"]).await;
    // A third conversation waits. It neither joins an account nor is sent.
    let third = Worker::connect(hub.connection(&gpu.connection.token), "third").await;
    let busy = Err(ModelError::Later {
        after_ms: Some(1000),
    });
    assert_eq!(third.ask().await.1, busy);
    assert_eq!(fixture.asked().len(), 2);
    let clients = fixture.log("request");
    drop((first, second));
    for client in &clients {
        eventually("the client ends", || !alive(&client["pid"])).await;
    }
    build.connection.stop("attempt-1").await.unwrap();
    gpu.connection.stop("attempt-1").await.unwrap();

    // The accounts were interrupted before an answer, so name them as a
    // worker's journal does. From then on each conversation stays.
    for (worker, id, account) in [(&build, "attempt-2", "one"), (&gpu, "attempt-2", "two")] {
        let mut attempt = worker.attempt(id);
        attempt.previous_account = Some(account.into());
        worker
            .post(&attempt)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
    }
    let (left, right) = tokio::join!(gpu.post(&gpu.attempt("attempt-3")).send(), async {
        build.post(&build.attempt("attempt-3")).send().await
    });
    left.unwrap().text().await.unwrap();
    right.unwrap().text().await.unwrap();
    assert_eq!(build.record("attempt-3").await.account.unwrap(), "one");
    assert_eq!(gpu.record("attempt-3").await.account.unwrap(), "two");
    hub.stop().await;
}

#[tokio::test]
async fn only_a_limit_moves_a_conversation_and_a_restart_does_not() {
    let fixture = Fixture::new(&json!({
        "one":{"replies":[failed(), text(), failed(), limited()]},
        "two":{"replies":[text(), text()]}
    }));
    let hub = fixture.hub(&["one", "two"], LIMITS).await;
    let worker = hub
        .worker(grant("build", &["claude/one", "claude/two"]))
        .await;
    let passing = |end| assert!(matches!(end, Err(ModelError::Later { .. })), "{end:?}");
    passing(worker.ask().await.1);
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    passing(worker.ask().await.1);
    assert_eq!(fixture.asked(), ["one", "one", "one"]);
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert_eq!(fixture.asked(), ["one", "one", "one", "one", "two"]);
    assert_eq!(worker.account().as_deref(), Some("two"));
    hub.stop().await;

    // Without its limits the first account would be the usual choice again.
    std::fs::remove_dir_all(fixture.0.path().join("limits")).unwrap();
    let hub = fixture.hub(&["one", "two"], LIMITS).await;
    let mut attempt = worker.attempt("attempt-9");
    attempt.previous_account = Some("two".into());
    let again = Worker::connect(hub.connection(&worker.connection.token), "talk").await;
    let sent = again.post(&attempt).send().await.unwrap();
    sent.text().await.unwrap();
    assert_eq!(again.record("attempt-9").await.account.unwrap(), "two");
    hub.stop().await;
}

#[tokio::test]
async fn a_lost_worker_ends_the_client_and_waiting_clients_stay_within_the_limit() {
    let fixture = Fixture::new(&json!({
        "one":{"helper":true,"replies":[hang(), text(), text()]}
    }));
    let limits = Limits {
        per_account: 1,
        clients: 1,
    };
    let hub = fixture.hub(&["one"], limits).await;
    let worker = hub.worker(grant("build", &["claude/one"])).await;
    let open = worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the request arrives", || fixture.asked().len() == 1).await;
    drop(open);
    let (client, helper) = (fixture.log("request"), fixture.log("helper"));
    let helper = &helper.last().unwrap()["helper"];
    eventually("the client ends", || !alive(&client[0]["pid"])).await;
    eventually("its helper ends", || !alive(helper)).await;
    worker.connection.stop("attempt-1").await.unwrap();

    // A client that waits for the next message makes room for another talk.
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    let waiting = fixture.log("request")[1]["pid"].clone();
    assert!(alive(&waiting));
    let other = Worker::connect(hub.connection(&worker.connection.token), "other").await;
    assert_eq!(other.ask().await.1, Ok(Stop::Done));
    eventually("the first client ends", || !alive(&waiting)).await;
    let kept = fixture.log("request")[2]["pid"].clone();
    assert!(alive(&kept));
    // A stopped hub leaves nothing behind.
    hub.stop().await;
    eventually("the last client ends", || !alive(&kept)).await;
}

#[tokio::test]
async fn the_last_place_goes_to_the_client_that_already_waits_for_this_conversation() {
    let fixture = Fixture::new(&json!({"one":{"replies":[text(), text(), text()]}}));
    let limits = Limits {
        per_account: 1,
        clients: 1,
    };
    let hub = fixture.hub(&["one"], limits).await;
    let worker = hub.worker(grant("build", &["claude/one"])).await;
    let mut request = support::request(MODEL);
    for _ in 0..2 {
        let (pieces, end) = worker.ask_for(&request, &Cancel::default()).await;
        assert_eq!(end, Ok(Stop::Done));
        let blocks = pieces.into_iter().filter_map(|piece| match piece {
            Piece::Block(block) => Some(block),
            _ => None,
        });
        let said = |role, blocks| ConversationItem { role, blocks };
        request.messages.extend([
            said(Role::Assistant, blocks.collect()),
            said(Role::User, vec![Block::Text("Next".into())]),
        ]);
    }
    let first = fixture.log("request")[0]["pid"].clone();
    assert_eq!(fixture.log("request")[1]["pid"], first);

    // A client that cannot go on ends before another one takes its place.
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert_ne!(fixture.log("request")[2]["pid"], first);
    assert!(!alive(&first));
    hub.stop().await;
}
