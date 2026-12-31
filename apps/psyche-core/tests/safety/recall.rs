// SPDX-License-Identifier: AGPL-3.0-only
//! The recall index beside the PostgreSQL seat, end to end. Settings come from
//! the environment, so a host with a scripted model runs in a child process.
use crate::{
    conversation::answer,
    postgres::{self, Database},
    support::{Gateway, binary},
};
use psys::{cli, live::App, models::RecallModels, program};
use psys_cognition::mind::ports::{Embed, PortError, Use};
use psys_outlets::{BoxFuture, Cancel};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

const QUESTION: &str = "Any tips to keep the kitchen clean?";
const MEMORY: &str = "We installed a granite countertop near the sink.";
const OTHER: &str = "Yesterday Omar polished some hallway mirrors.";
const NOTICE: &str = "builds its own in memory";

/// A model name and its vector size.
struct Scripted(&'static str, usize);

impl Embed for Scripted {
    fn name(&self) -> &str {
        self.0
    }
    fn dims(&self) -> usize {
        self.1
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        let rows = texts.iter().map(|text| {
            if purpose == Use::Stored && [MEMORY, OTHER].contains(&text.as_str()) {
                eprintln!("STORED {text}");
            }
            let mut row = vec![0.0; self.1];
            (row[0], row[1]) = match text.as_str() {
                QUESTION => (1.0, 0.0),
                MEMORY => (0.96, 0.28),
                OTHER => (0.8, 0.6),
                _ => (-1.0, 0.0),
            };
            row
        });
        let rows = rows.collect();
        Box::pin(async { Ok(rows) })
    }
}

#[test]
fn scripted_host() {
    let Ok(model) = std::env::var("PSYCHE_TEST_MODEL") else {
        return;
    };
    let embed: Option<Arc<dyn Embed>> = match model.as_str() {
        "first" => Some(Arc::new(Scripted("first", 2))),
        "second" => Some(Arc::new(Scripted("second", 2))),
        "wide" => Some(Arc::new(Scripted("wide", 3))),
        _ => None,
    };
    let args = std::env::var("PSYCHE_TEST_SESSION").unwrap();
    let exit = program::execute(
        &App::default().with_recall_models(RecallModels { embed, judge: None }),
        cli::parse(arguments("run", &args, "moirai", &[QUESTION])).unwrap(),
        &std::env::current_dir().unwrap(),
        std::io::empty(),
        &mut std::io::stderr(),
        &mut std::io::stderr(),
    );
    assert!(matches!(exit, Ok(cli::Exit::Success)));
}

fn arguments(mode: &str, session: &str, engines: &str, rest: &[&str]) -> Vec<String> {
    let fixed = [
        mode,
        "--model",
        "fixture",
        "--session",
        session,
        "--engines",
        engines,
    ];
    fixed.iter().chain(rest).map(|s| (*s).to_owned()).collect()
}

struct Home<'a> {
    dir: tempfile::TempDir,
    database: &'a Database,
}

impl<'a> Home<'a> {
    /// One earlier conversation for each line.
    fn new(database: &'a Database, lines: &[&str]) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        let home = Self { dir, database };
        for (i, line) in lines.iter().enumerate() {
            home.talk(&format!("day-{i}"), line);
        }
        home
    }

    fn command(&self, command: &mut Command, gateway: &Gateway) {
        command
            .current_dir(self.dir.path().join("work"))
            .env("PSYCHE_HOME", self.dir.path())
            .env("PSYCHE_SEAT_POSTGRES", &self.database.url)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local");
    }

    fn talk(&self, session: &str, text: &str) -> String {
        self.exchange(session, text, "DONE")
    }

    fn exchange(&self, session: &str, text: &str, reply: &'static str) -> String {
        let gateway = Gateway::routed(1000, |_| Some(answer(reply)));
        let mut command = binary();
        self.command(&mut command, &gateway);
        let args = arguments("run", session, "none", &[text]);
        let output = command.args(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Ask in a new conversation. Returns the chat request and the log.
    fn ask(&self, session: &str, model: &str) -> (String, String) {
        let bin = self.dir.path().join("bin");
        if !bin.exists() {
            // An installed product has its worker beside it.
            fs::create_dir(&bin).unwrap();
            let built = binary().get_program().to_owned();
            let worker = Path::new(&built).with_file_name("psyche-worker");
            fs::hard_link(worker, bin.join("psyche-worker")).unwrap();
            fs::hard_link(std::env::current_exe().unwrap(), bin.join("host")).unwrap();
        }
        // The background worker may also ask. It gets no usable answer.
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = Command::new(bin.join("host"));
        command
            .env_clear()
            .args(["--exact", "recall::scripted_host", "--nocapture"])
            .env("PSYCHE_TEST_MODEL", model)
            .env("PSYCHE_TEST_SESSION", session);
        self.command(&mut command, &gateway);
        let output = command.stdin(Stdio::null()).output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{log}");
        let requests = gateway.requests();
        let chat = |r: &&Value| r["text"]["format"].is_null();
        let chat = requests.iter().find(chat).unwrap();
        (chat["input"].to_string(), log)
    }

    /// Ask until the chat holds the memory. A lookup has a short time limit, and
    /// a busy machine can miss it. Every attempt must search the same index.
    fn find(&self, session: &str, model: &str, memory: &str) -> (String, String) {
        let mut logs = String::new();
        for attempt in 0..3 {
            let (sent, log) = self.ask(&format!("{session}-{attempt}"), model);
            logs.push_str(&log);
            if sent.contains(memory) {
                return (sent, logs);
            }
        }
        panic!("{model} never found the memory: {logs}");
    }

    /// The journal in which the person said this, before any note repeats it.
    fn session(&self, text: &str) -> PathBuf {
        let mut folders = vec![self.dir.path().join("sessions")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if fs::read_to_string(&path).is_ok_and(|s| s.contains(text)) {
                    return path;
                }
            }
        }
        panic!("no session holds {text}");
    }

    /// Withdraw through an open session instead of a single command.
    fn forget_live(&self, session: &str, request: &str) -> String {
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = binary();
        self.command(&mut command, &gateway);
        let mut child = command
            .env("PSYCHE_ENGINES", "none")
            .args(["rpc", "--model", "fixture", "--session", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let line = json!({"type":"prompt","id":1,"text":request});
        writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
        let output = child.wait_with_output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Database {
    async fn rows(&self) -> Vec<String> {
        let sql = "SELECT (to_jsonb(d) - 'seq')::text FROM psyche_atropos.docs d ORDER BY 1";
        let rows = self.db.query(sql, &[]).await.unwrap();
        rows.iter().map(|row| row.get(0)).collect()
    }

    /// The row versions that hold a text. Rebuilding would replace them.
    async fn versions(&self, text: &str) -> Vec<String> {
        self.db
            .query(
                "SELECT owner||' '||xmin::text FROM psyche_atropos.docs
                 WHERE position($1 in body::text)>0 ORDER BY 1",
                &[&text],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn a_reopened_folder_searches_the_kept_index_and_forgets_with_it() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY, OTHER]);
        home.exchange("gate", "My gate code is 77120945.", "77120945 it is.");
        // Without a model the index holds words only and has no width yet.
        let (_, log) = home.ask("words", "none");
        assert!(!log.contains(NOTICE), "{log}");
        let words = source.versions(MEMORY).await;
        assert_eq!(words.len(), 1);

        // No word is shared, so only a vector can find the memory.
        let (_, log) = home.find("one", "first", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        assert!(!log.contains(NOTICE), "{log}");

        // Another process finds it again without embedding or writing it.
        let kept = source.versions(MEMORY).await;
        assert_eq!(kept.len(), 1);
        let (_, log) = home.find("two", "first", MEMORY);
        assert!(!log.contains("STORED"), "{log}");
        assert_eq!(source.versions(MEMORY).await, kept);

        // A dropped view comes back from the seat and the journals, row by row.
        let rows = source.rows().await;
        assert!(!rows.is_empty());
        let drop = "DROP SCHEMA psyche_atropos CASCADE";
        source.db.batch_execute(drop).await.unwrap();
        let (_, log) = home.find("rebuilt", "first", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        let rebuilt = source.rows().await;
        // The questions since then add rows. None of the earlier ones differs.
        for row in &rows {
            assert!(rebuilt.contains(row), "{row}");
        }

        // Both ways to forget erase the words before they report success.
        // Neither session selects memory.
        let receipt = home.talk("day-0", "Forget the message about the granite countertop.");
        assert!(
            receipt.contains("PostgreSQL store confirmed it"),
            "{receipt}"
        );
        assert!(source.versions("granite").await.is_empty());
        assert!(!source.versions(OTHER).await.is_empty());
        // A reply that repeated the words loses them with the message.
        assert_eq!(source.versions("77120945").await.len(), 2);
        home.talk("gate", "Forget the message about my gate code.");
        assert!(source.versions("77120945").await.is_empty());
        let receipt = home.forget_live("day-1", "Forget the message about the hallway mirrors.");
        assert!(
            receipt.contains("PostgreSQL store confirmed it"),
            "{receipt}"
        );
        assert!(source.versions("mirrors").await.is_empty());
        let (sent, log) = home.ask("three", "first");
        assert!(
            !sent.contains("granite") && !sent.contains("mirrors"),
            "{sent}"
        );
        assert!(!log.contains("STORED"), "{log}");
        assert!(source.versions("granite").await.is_empty());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn folders_and_models_in_one_database_stay_apart() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY]);
        let session = home.session(MEMORY);
        home.find("one", "first", MEMORY);

        // The same person in another folder has another journal.
        let other = Home::new(&source, &[OTHER]);
        let (sent, _) = other.find("one", "first", OTHER);
        assert!(!sent.contains(MEMORY), "{sent}");
        assert!(!home.ask("two", "first").0.contains(OTHER));

        // Another model starts this folder over and leaves the other alone.
        let kept = source.versions(OTHER).await;
        let (_, log) = home.find("three", "second", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(source.versions(OTHER).await, kept);

        // A session that cannot be read leaves the index and returns repaired.
        let saved = fs::read(&session).unwrap();
        fs::write(&session, b"damaged\n").unwrap();
        assert!(!home.ask("lost", "second").0.contains(MEMORY));
        fs::write(&session, saved).unwrap();
        home.find("back", "second", MEMORY);

        // Another width cannot share the database. Recall still works.
        let (_, log) = home.find("four", "wide", MEMORY);
        assert!(log.contains(NOTICE), "{log}");
        let (_, log) = home.find("five", "second", MEMORY);
        assert!(!log.contains("STORED"), "{log}");
    })
    .await;
}
