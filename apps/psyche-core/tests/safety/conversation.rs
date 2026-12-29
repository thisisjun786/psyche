// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::support::{Gateway, binary};
use psyche_cognition::moirai::Remember;
use psyche_outlets::{
    commit::Commit,
    past::{By, Past, What},
};
use psyche_record::{Entries, Sessions, SummaryPage};
use psyche_seat_pg::{Journal, PostgresSeat, local_config};
use psyche_storage::recovery::Ledger;
use psyche_types::{Entry, Owner, SessionKey};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub const PRIVATE: &str = "My locker number is 839271";
pub const KEPT: &str = "The orchard is in Bristol";
const CARD: &str = "The visitor prefers the west lockers.";
const FORGET: &str = "Forget the message where I told you my locker number.";
const DIR: &str = "PSYCHE_RECOVERY_DIR";
const CHECKPOINT: &str = "PSYCHE_RECOVERY_CHECKPOINT";

pub fn response(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

pub fn answer(text: &str) -> String {
    response(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}))
}

pub fn success(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: name.into(),
    }
}

fn checkpoint(log: &Ledger) -> String {
    let mark = log.checkpoint().unwrap();
    format!("{}:{}", mark.ledger, mark.head)
}

pub struct Core<'a> {
    home: PathBuf,
    url: &'a str,
    dir: &'a Path,
    log: &'a Ledger,
}

impl<'a> Core<'a> {
    pub fn new(home: PathBuf, url: &'a str, dir: &'a Path, log: &'a Ledger) -> Self {
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(dir.join("work")).unwrap();
        Self {
            home,
            url,
            dir,
            log,
        }
    }

    pub fn run(&self, gateway: &Gateway, session: &str, engines: &str) -> Command {
        self.command("run", gateway, session, engines)
    }

    pub fn command(&self, mode: &str, gateway: &Gateway, session: &str, engines: &str) -> Command {
        let mut cmd = binary();
        // Restoring Psyche leaves the project folder where it was.
        cmd.current_dir(self.dir.join("work"))
            .env("PSYCHE_HOME", &self.home)
            .env("PSYCHE_SEAT_POSTGRES", self.url)
            .env(DIR, self.dir)
            .env(CHECKPOINT, checkpoint(self.log))
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_ENGINES", engines)
            .args([mode, "--model", "fixture", "--session", session]);
        cmd
    }

    pub fn entries(&self, name: &str) -> Entries {
        Sessions::at(self.home.join("sessions"))
            .entries(&key(name))
            .unwrap()
    }

    pub async fn record(&self) -> u64 {
        // A day that ended an hour ago gives Cradle one independent event.
        let minute = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 60;
        let begin = minute - 600;
        let village = json!({"begin":begin*60000,"utc_offset_min":0,
            "cast":[{"id":"a","name":"Ari","character":"Gardener","voice":"plain",
                "home":"garden","wakes":begin%1440,"sleeps":(minute-60)%1440}],
            "places":[{"id":"garden","name":"Garden"}]});
        fs::write(self.home.join("cradle.json"), village.to_string()).unwrap();
        let server = Gateway::new(vec![answer("Noted."), answer(PRIVATE), answer("Done.")]);
        success(
            self.run(&server, "source", "cradle")
                .arg("--wait-engines")
                .arg(format!("{PRIVATE}. {}", "old inventory ".repeat(800))),
        );
        success(
            self.run(&server, "source", "none")
                .env("PSYCHE_CONTEXT_WINDOW", "18384")
                .arg(KEPT),
        );
        let [_, summary, retry]: [Value; 3] = server.requests().try_into().unwrap();
        assert!(summary.to_string().contains("concise handoff"));
        assert!(summary.to_string().contains(PRIVATE));
        assert!(retry.to_string().contains(PRIVATE));
        assert!(!retry.to_string().contains("old inventory"));
        let entries = self.entries("source");
        assert!(
            entries.items.iter().any(
                |item| matches!(&item.event, Entry::Shortened(s) if s.summary.contains(PRIVATE))
            )
        );
        let seq = entries
            .items
            .iter()
            .find(|item| matches!(&item.event, Entry::Words(m) if m.text.contains(PRIVATE)))
            .unwrap()
            .seq;
        self.trace(true);
        self.remember().await;
        seq
    }

    // Feed the actual ended lines to Moirai without adding a second copy
    // of the private words in the arguments of a model-issued tool call.
    async fn remember(&self) {
        let folder = self.home.join("sessions");
        let [id, token]: [String; 2] =
            serde_json::from_slice(&fs::read(folder.join("engines.postgres")).unwrap()).unwrap();
        let (config, _) = local_config(self.url).unwrap();
        let log = self.log.clone();
        let seat = Arc::new(
            PostgresSeat::open_journal(config, Some(Journal { id, token }))
                .await
                .unwrap()
                .with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root)),
        );
        seat.start("moirai").await.unwrap();
        let memory = Remember::new(seat.clone());
        let sessions = Sessions::at(folder);
        let owner = key("source").owner;
        let runs = sessions.ended(&owner).await.unwrap();
        assert_eq!(runs.len(), 2);
        for (source, at) in runs {
            let run = sessions.stretch(&owner, &source).await.unwrap().unwrap();
            let line = run
                .lines
                .iter()
                .find(|line| matches!(line.what, What::Said { by: By::Person, .. }))
                .unwrap();
            let quote = match &line.what {
                What::Said { text, .. } if text.contains(PRIVATE) => PRIVATE,
                _ => KEPT,
            };
            seat.register_source(&line.source).await.unwrap();
            memory.keep(&owner, line, quote, at).await.unwrap();
        }
    }

    pub fn delegate(&self, name: &str, present: bool) {
        let task = "Review the locker and orchard inventory.";
        let args = json!({"name":"critic","task":task}).to_string();
        let call = response(json!({"type":"function_call","call_id":"review",
            "name":"delegate","arguments":args}));
        let server = Gateway::new(vec![call, answer("Reviewed."), answer("Done.")]);
        let stdout = success(self.run(&server, name, "moirai").args([
            "--jsonl",
            "--allow",
            "delegate",
            "Check the locker and orchard details.",
        ]));
        let question = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|e| e["type"] == "permission")
            .expect("delegation approval");
        assert_eq!(question["tool"], "delegate");
        assert_eq!(question["arguments"], args);
        let [parent, child, final_request]: [Value; 3] = server.requests().try_into().unwrap();
        assert_eq!(child["input"][0]["content"][0]["text"], task);
        assert!(parent["input"].to_string().contains(KEPT));
        assert_eq!(parent["input"].to_string().contains(PRIVATE), present);
        assert_eq!(self.entries(name).items.iter().any(|item|
            matches!(&item.event, Entry::Note(plug, n) if plug.starts_with("moirai.") && n.text.contains(PRIVATE))
        ), present);
        for private in ["839271", KEPT] {
            assert!(!question.to_string().contains(private));
            assert!(!child.to_string().contains(private));
        }
        if !present {
            for request in [parent, final_request] {
                assert!(!request.to_string().contains("839271"));
            }
        }
    }

    fn trace(&self, present: bool) {
        let trace = self.entries("source").summary_trace();
        let latest = trace.latest().unwrap();
        assert_eq!(latest.text.contains("839271"), present);
        let mut found = false;
        let mut todo = vec![latest.id];
        while let Some(id) = todo.pop() {
            match trace.expand(id, 0, usize::MAX).unwrap() {
                SummaryPage::Summaries(nodes) => {
                    for node in nodes {
                        if !present {
                            assert!(!node.text.contains("839271"));
                        }
                        todo.push(node.id);
                    }
                }
                SummaryPage::Messages(items) => {
                    found |= items.iter().any(
                        |item| matches!(&item.event, Entry::Words(m) if m.text.contains("839271")),
                    );
                }
            }
        }
        assert_eq!(found, present);
    }

    // A host can render an inference in different words on a private peer card.
    // Bind it to the same actual sources as the memory used for delegation.
    pub async fn add_card(&self) {
        use psyche_permission::{Gate, Rules};
        use psyche_types::{Call, Note, Seen};
        struct Deny;
        impl Rules for Deny {
            fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
                Some(false)
            }
        }
        let entries = self.entries("before");
        let from = entries
            .items
            .iter()
            .find_map(|item| match &item.event {
                Entry::Note(_, note) if note.text.contains(PRIVATE) => Some(note.from.clone()),
                _ => None,
            })
            .unwrap();
        assert!(!from.is_empty());
        let who = key("before");
        let file = Sessions::at(self.home.join("sessions"))
            .resume(&who)
            .unwrap();
        let gate = Gate::new(Box::new(Deny));
        let mut session =
            psyche_record::Session::open(who, entries.items.last().unwrap().run, &gate, file)
                .await
                .unwrap();
        session
            .record(Entry::Note(
                "peer.card".into(),
                Note {
                    text: CARD.into(),
                    seen: Seen::ModelOnly,
                    from,
                },
            ))
            .await
            .unwrap();
        assert!(
            self.entries("before")
                .items
                .iter()
                .any(|item| matches!(&item.event, Entry::Note(_, n) if n.text == CARD))
        );
    }

    pub fn block_private_delegation(&self) {
        let args = json!({"name":"critic","task":format!("Review: {PRIVATE}")}).to_string();
        let call = response(json!({"type":"function_call","call_id":"blocked",
            "name":"delegate","arguments":args}));
        let server = Gateway::new(vec![call, answer("Stopped."), answer("Unexpected child.")]);
        let output = self
            .run(&server, "blocked", "moirai")
            .args([
                "--jsonl",
                "--allow",
                "delegate",
                "Check the locker details.",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        let events = String::from_utf8(output.stdout).unwrap();
        assert!(!events.contains("839271"));
        assert!(!events.contains(r#""type":"permission""#));
        let [first, _]: [Value; 2] = server.requests().try_into().unwrap();
        assert!(first["input"].to_string().contains(PRIVATE));
        assert!(
            !self
                .entries("blocked")
                .items
                .iter()
                .any(|item| matches!(item.event, Entry::Question { .. } | Entry::ChildStarted(_)))
        );
    }

    pub fn approved(&self) -> bool {
        self.entries("before")
            .items
            .iter()
            .find_map(|item| match item.event {
                Entry::QuestionClosed { yes, .. } => Some(yes),
                _ => None,
            })
            .expect("recorded delegation decision")
    }

    fn raw_copies(&self) -> usize {
        fs::read_dir(self.home.join("sessions"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .flat_map(|path| fs::read_dir(path).unwrap())
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .map(|path| fs::read_to_string(path).unwrap().matches("839271").count())
            .sum()
    }

    pub fn snapshot_into(&self, other: &Self) {
        fn copy(from: &Path, to: &Path) {
            fs::create_dir(to).unwrap();
            for entry in fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let dest = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy(&entry.path(), &dest);
                } else {
                    fs::copy(entry.path(), dest).unwrap();
                }
            }
        }
        copy(&self.home.join("sessions"), &other.home.join("sessions"));
        assert_eq!(self.entries("source"), other.entries("source"));
        // The user arrival, shortened summary and recalled note are on disk.
        assert!(self.raw_copies() >= 3);
        assert_eq!(self.raw_copies(), other.raw_copies());
    }

    pub fn reject_unlogged_forget(&self, seq: u64) {
        let other = tempfile::tempdir().unwrap();
        let wrong = Ledger::create(other.path()).unwrap();
        let server = Gateway::new(vec![answer("Unexpected call.")]);
        let before = self.log.checkpoint().unwrap();
        for case in ["absent", "incomplete", "stale", "wrong installation"] {
            let mut cmd = self.run(&server, "source", "none");
            match case {
                "absent" => cmd.env_remove(DIR).env_remove(CHECKPOINT),
                "incomplete" => cmd.env_remove(CHECKPOINT),
                "stale" => cmd.env(CHECKPOINT, format!("{}:{}", before.ledger, "0".repeat(64))),
                _ => cmd
                    .env(DIR, other.path())
                    .env(CHECKPOINT, checkpoint(&wrong)),
            };
            let output = cmd.args(["--jsonl", FORGET]).output().unwrap();
            assert!(!output.status.success(), "{case}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(!stdout.contains("Forgot message"));
            for line in stdout.lines() {
                if let Ok(event) = serde_json::from_str::<Value>(line) {
                    assert_ne!(event["type"], "forgotten");
                }
            }
            assert!(!String::from_utf8_lossy(&output.stderr).contains("Forgot message"));
            assert!(server.requests().is_empty());
            assert!(!self.entries("source").withdrawn.contains(&seq));
            assert_eq!(self.log.checkpoint().unwrap(), before);
        }
    }

    pub fn reject_uncommitted_forget(&self, seq: u64) {
        let server = Gateway::new(vec![answer("Unexpected call.")]);
        let before = self.log.checkpoint().unwrap();
        let output = self
            .run(&server, "source", "none")
            .args(["--jsonl", FORGET])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let events = String::from_utf8(output.stdout).unwrap();
        assert!(events.contains("withdrawal_unconfirmed"));
        assert!(!events.contains("forgotten"));
        assert!(server.requests().is_empty());
        // The write-ahead ledger is durable even though PostgreSQL rolled
        // back. A lost response is never evidence that nothing happened.
        assert_ne!(self.log.checkpoint().unwrap(), before);
        assert!(!self.entries("source").withdrawn.contains(&seq));
    }

    pub fn forget(&self, seq: u64) {
        let server = Gateway::new(vec![answer("Unexpected call.")]);
        let before = self.log.checkpoint().unwrap();
        let stdout = success(self.run(&server, "source", "none").arg(FORGET));
        assert!(stdout.contains(&format!("Forgot message {seq}")));
        assert!(server.requests().is_empty());
        assert_ne!(self.log.checkpoint().unwrap(), before);
        assert!(self.entries("source").withdrawn.contains(&seq));
    }

    pub fn reopen(&self, seq: u64) {
        let server = Gateway::new(vec![answer("Done.")]);
        success(self.run(&server, "source", "none").arg("Continue."));
        // Withdrawal rebuilds the handoff locally before the first send.
        let [retry]: [Value; 1] = server.requests().try_into().unwrap();
        assert!(retry.to_string().contains("[withdrawn by the user]"));
        assert!(retry.to_string().contains(KEPT));
        assert!(!retry.to_string().contains("839271"));
        let entries = self.entries("source");
        assert!(entries.withdrawn.contains(&seq));
        assert!(
            entries
                .items
                .iter()
                .any(|item| matches!(&item.event, Entry::Shortened(s) if s.reason == "withdrawal"))
        );
        for item in &entries.items {
            match &item.event {
                Entry::Words(m) if item.seq == seq => assert!(m.text.is_empty()),
                Entry::Shortened(s) => {
                    assert!(!s.summary.contains("839271"));
                    assert!(s.notes.iter().all(|n| !n.text.contains("839271")));
                }
                _ => {}
            }
        }
        self.trace(false);
        // Recheck the existing session that previously received the private
        // note, as well as a fresh session with no cached context.
        let server = Gateway::new(vec![answer("Done.")]);
        success(
            self.run(&server, "before", "moirai")
                .arg("Continue the review."),
        );
        let [request]: [Value; 1] = server.requests().try_into().unwrap();
        assert!(!request.to_string().contains("839271"));
        assert!(!request.to_string().contains(CARD));
        let old = self.entries("before");
        assert!(
            !old.items
                .iter()
                .any(|item| matches!(&item.event, Entry::Note(_, n) if n.text == CARD))
        );
        assert!(
            old.items
                .iter()
                .all(|item| !matches!(&item.event, Entry::Note(_, n) if n.text.contains("839271")))
        );
        assert!(self.approved());
        self.delegate("after", false);
        assert_eq!(self.raw_copies(), 0, "journal text survived reopening");
    }
}

#[test]
fn recovery_settings_cannot_fall_back_or_create_a_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let log = Ledger::create(root).unwrap();
    let core = Core::new(root.join("home"), "host=/missing", root, &log);
    let server = Gateway::new(vec![answer("Unexpected call.")]);
    let mark = log.checkpoint().unwrap();
    for bad in [
        format!("invalid-uuid:{}", mark.head),
        format!("{}:invalid-digest", mark.ledger),
    ] {
        let output = core
            .run(&server, "source", "none")
            .env(CHECKPOINT, &bad)
            .arg(FORGET)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(&bad));
    }
    let no_db = core
        .run(&server, "source", "none")
        .env_remove("PSYCHE_SEAT_POSTGRES")
        .arg(FORGET)
        .output()
        .unwrap();
    assert_eq!(no_db.status.code(), Some(3));
    let empty = root.join("empty");
    fs::create_dir(&empty).unwrap();
    let missing = core
        .run(&server, "source", "none")
        .env(DIR, &empty)
        .arg(FORGET)
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(4));
    assert_eq!(fs::read_dir(empty).unwrap().count(), 0);
    assert!(!core.home.join("sessions/engines.json").exists());
    assert!(server.requests().is_empty());
}
