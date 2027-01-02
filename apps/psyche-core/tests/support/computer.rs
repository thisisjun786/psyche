// SPDX-License-Identifier: AGPL-3.0-only
//! The installed program on a computer of its own, with a database, a home and a Git.
use crate::rpc::Rpc;
use psys_mock_gateway::MockGateway;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_postgres::NoTls;

const REASON: &str = "requires a disposable local PostgreSQL with database creation rights and Git";

pub fn sql(text: &str) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect(REASON);
        let (client, driver) = tokio_postgres::connect(&url, NoTls).await.unwrap();
        tokio::spawn(driver);
        client.batch_execute(text).await.unwrap();
    });
}

/// One computer with a database, a home and a Git of its own.
pub struct Computer {
    pub root: tempfile::TempDir,
    pub databases: Vec<String>,
    pub settings: Vec<(String, String)>,
    pub made: Cell<u32>,
}

impl Drop for Computer {
    fn drop(&mut self) {
        for name in &self.databases {
            sql(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}

impl Computer {
    pub fn new(name: &str) -> Self {
        let mut computer = Self {
            root: tempfile::tempdir().unwrap(),
            databases: Vec::new(),
            settings: Vec::new(),
            made: Cell::new(0),
        };
        fs::write(
            computer.at("gitconfig"),
            "[user]\n\tname = Jo\n\temail = jo@example.org\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let address = computer.database(name);
        computer.set("PSYCHE_SEAT_POSTGRES", address);
        computer
    }

    pub fn database(&mut self, name: &str) -> String {
        let name = format!("git_{}_{name}", std::process::id());
        sql(&format!("CREATE DATABASE {name}"));
        let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
        self.databases.push(name.clone());
        match url.starts_with("postgres") {
            true => format!("{}/{name}", url.rsplit_once('/').unwrap().0),
            false => format!("{url} dbname={name}"),
        }
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.settings.push((name.into(), value.into()));
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    pub fn ready(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.root.path())
            .env("PSYCHE_HOME", self.at("home"))
            .env("GIT_CONFIG_GLOBAL", self.at("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(self.settings.iter().map(|(name, value)| (name, value)))
            .current_dir(self.root.path());
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
        self.ready(&mut command);
        command.args(args);
        command
    }

    pub fn psyche(&self, args: &[&str]) -> String {
        success(self.command(args).output().unwrap(), args)
    }
}

pub fn success(out: Output, args: &[&str]) -> String {
    let why = String::from_utf8_lossy(&out.stderr);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{args:?}: {why}{said}");
    said.trim_end().to_owned()
}

/// Every request to the model by the name of its shape, and `chat` for the conversation.
pub type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// A claim in the memory: the record, its words and the sources that it names.
pub type Learned = (i64, String, Vec<String>);

impl Computer {
    /// What the memory holds in the database. This only looks.
    pub fn learned(&self) -> Vec<Learned> {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let (_, url) = &self.settings[0];
            let (client, driver) = tokio_postgres::connect(url, NoTls).await.unwrap();
            tokio::spawn(driver);
            // A record outlives its withdrawal, and then has no words.
            let sql = "SELECT seq, body, parents FROM psyche_seat.records
                WHERE kind='mind_claim' AND body<>'' ORDER BY seq";
            let rows = client.query(sql, &[]).await.unwrap();
            let claim = |row: &tokio_postgres::Row| {
                let body: Value = serde_json::from_str(row.get(1)).unwrap();
                (
                    row.get(0),
                    body["text"].as_str().unwrap().into(),
                    row.get(2),
                )
            };
            rows.iter().map(claim).collect()
        })
    }

    pub fn until_learned(&self, words: &str) -> Learned {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let found = self
                .learned()
                .into_iter()
                .find(|(_, text, _)| text == words);
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < end, "waited for {words}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn talk(&self, gateway: &MockGateway, session: &str) -> Rpc {
        let mut command = self.command(&["rpc", "--session", session, "--model", "fixture"]);
        command
            .env("PSYCHE_ENGINES", "moirai")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        let rpc = Rpc::spawn(&mut command);
        let end = Instant::now() + Duration::from_secs(30);
        while rpc.next_event(end)["type"] != "ready" {}
        rpc
    }

    /// Say one thing in a conversation of its own, and return what the model was sent for it.
    pub fn asks(&self, gateway: &MockGateway, seen: &Seen, session: &str, text: &str) -> String {
        let mut rpc = self.talk(gateway, session);
        rpc.send(json!({"type":"prompt","id":1,"text":text}));
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let event = rpc.next_event(end);
            assert_ne!(event["type"], "error", "{event}");
            if event["type"] == "done" {
                break;
            }
        }
        rpc.finish(0);
        let seen = seen.lock().unwrap();
        let chat = seen.iter().rfind(|(name, _)| name == "chat");
        chat.unwrap().1["input"].to_string()
    }
}
