// SPDX-License-Identifier: AGPL-3.0-only
//! A product can leave Psyche Core for a core of its own and come back.
//! Each step is a separate process on the same stored conversation.
//! Both cores run real shell effects, which require native x86-64 Linux confinement.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]

#[path = "cross_core/harbor.rs"]
mod harbor;
mod support;

use harbor::Job;
use psys_outlets::commit::{Record, RecordReader};
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Sessions;
use psys_types::{Entry, How, Item, Owner, SessionKey};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use support::Gateway;

const JOB: &str = "HARBOR_JOB";
const LIMIT: Duration = Duration::from_secs(20);
const BRISTOL: &str = "The orchard is in Bristol";
const YORK: &str = "The orchard is in York";
/// What the model reads in place of a result nobody saw.
const UNKNOWN: &str = "[tool outcome unknown]";

/// The program of the second core. Without a job this process is the test run.
#[tokio::test(flavor = "multi_thread")]
async fn harbor_core_process() {
    let Ok(job) = std::env::var(JOB) else {
        return;
    };
    println!(
        "{}",
        harbor::serve(serde_json::from_str(&job).unwrap()).await
    );
}

fn response(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn done() -> String {
    response(json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]
    }))
}

fn call(id: &str, tool: &str, args: Value) -> String {
    response(json!({
        "type":"function_call","call_id":id,"name":tool,"arguments":args.to_string()
    }))
}

fn log(crate_name: &str) -> String {
    let command = format!("echo {crate_name} >> crates.log");
    call(crate_name, "shell", json!({ "command": command }))
}

struct Store(tempfile::TempDir);

impl Store {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        Self(dir)
    }

    fn product() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/contract/example")
    }

    fn sessions(&self) -> PathBuf {
        self.0.path().join("sessions")
    }

    fn work(&self, file: &str) -> PathBuf {
        self.0.path().join("work").join(file)
    }

    fn psyche(&self, gateway: &Gateway, session: &str, words: &str) -> Command {
        let mut command = support::binary();
        command
            .current_dir(self.work(""))
            .env("PSYCHE_HOME", self.0.path())
            .env("PSYCHE_PRODUCT", Self::product())
            .env("PSYCHE_AGENT", "mara")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["run", "--model", "fixture", "--session", session])
            .args(["--allow", "remember,shell", words]);
        command
    }

    fn harbor(&self, gateway: &Gateway, words: &str, correction: Option<&str>) -> Command {
        let job = Job {
            product: Self::product(),
            agent: "mara".into(),
            sessions: self.sessions(),
            worker: Path::new(env!("CARGO_BIN_EXE_psyche")).with_file_name("psyche-worker"),
            session: "voyage".into(),
            words: words.into(),
            correction: correction.map(Into::into),
        };
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .env(JOB, serde_json::to_string(&job).unwrap())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["--exact", "harbor_core_process", "--nocapture"]);
        command
    }

    fn owner() -> Owner {
        Owner::new("Harbor", "local", "mara").unwrap()
    }

    fn items(&self) -> Vec<Item> {
        let key = SessionKey {
            owner: Self::owner(),
            name: "voyage".into(),
        };
        Sessions::at(self.sessions()).entries(&key).unwrap().items
    }

    fn results(&self) -> Vec<(String, How)> {
        let results = self.items().into_iter().filter_map(|i| match i.event {
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => Some((id, how)),
            _ => None,
        });
        results.collect()
    }

    fn said(&self) -> Vec<String> {
        let said = self.items().into_iter().filter_map(|i| match i.event {
            Entry::Words(message) => Some(message.text),
            _ => None,
        });
        said.collect()
    }

    /// The journal file as it lies on disk.
    fn journal(&self) -> Vec<u8> {
        let owners = fs::read_dir(self.sessions()).unwrap();
        let mut files = owners
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .flat_map(|p| fs::read_dir(p).unwrap())
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"));
        let journal = fs::read(files.next().unwrap()).unwrap();
        assert!(files.next().is_none(), "expected one conversation");
        journal
    }

    async fn memories(&self) -> Vec<Record> {
        let seat = FileSeat::open(self.sessions().join("engines.json")).unwrap();
        let mut rows = seat.read("moirai", &Self::owner(), 0, 100).await.unwrap();
        // Psyche Core also draws from ended conversations in the background.
        // The scripted gateway refuses that work, which can leave a give-up.
        rows.retain(|row| row.proposal.kind == "memory");
        rows
    }
}

/// Run to the end against scripted replies and return the requests.
fn finish(mut command: Command, gateway: &Gateway) -> Vec<String> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("DONE"));
    let requests = gateway.requests();
    requests.iter().map(|r| r["input"].to_string()).collect()
}

struct Running(Child);

impl Running {
    fn start(mut command: Command) -> Self {
        let quiet = command.stdout(Stdio::null()).stderr(Stdio::null());
        Self(quiet.spawn().unwrap())
    }

    fn wait_for(&mut self, what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !ready() {
            assert_eq!(self.0.try_wait().unwrap(), None, "exited before {what}");
            assert!(Instant::now() < deadline, "timed out before {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Kill the core once its tool has finished and the model has been asked to
/// go on. The answer never arrives, so the turn stays open.
fn cut(tool_call: String, command: impl FnOnce(&Gateway) -> Command) {
    let mut tool_call = Some(tool_call);
    let (asked, waiting) = mpsc::channel();
    let (killed, released) = mpsc::channel::<()>();
    let gateway = Gateway::routed(2, move |_| {
        tool_call.take().or_else(|| {
            let _ = asked.send(());
            let _ = released.recv();
            None
        })
    });
    let mut core = Running::start(command(&gateway));
    core.wait_for("the next request", || waiting.try_recv().is_ok());
    drop(core);
    drop(killed);
}

fn count(text: &str, part: &str) -> usize {
    text.matches(part).count()
}

#[tokio::test]
async fn a_conversation_moves_to_another_core_and_back_without_loss_or_repeats() {
    let store = Store::new();
    let remember = format!("Remember: {BRISTOL}.");
    let correct = format!("Correction: {YORK}.");

    // Psyche Core saves a memory, then dies in the middle of the next turn.
    let gateway = Gateway::new(vec![
        call("save", "remember", json!({ "quote": BRISTOL })),
        done(),
    ]);
    finish(store.psyche(&gateway, "voyage", &remember), &gateway);
    cut(log("one"), |g| store.psyche(g, "voyage", "Log crate one."));
    let from_psyche = store.journal();
    let first = store.memories().await;
    assert_eq!(first.len(), 1);
    assert!(first[0].proposal.body.0.contains(BRISTOL));

    // Harbor finishes that turn from the journal, recalls the memory, corrects
    // it, does work of its own and then dies in the middle of a turn too.
    let gateway = Gateway::new(vec![log("two"), done()]);
    let sent = finish(store.harbor(&gateway, &correct, Some(YORK)), &gateway);
    assert_eq!(sent.len(), 2);
    assert_eq!(count(&sent[0], "function_call_output"), 2, "{}", sent[0]);
    assert_eq!(count(&sent[0], &correct), 1);
    // Once in the first message, once in its tool call, and the recalled
    // fact with its quote. Only the stored memory can supply the last two.
    assert_eq!(count(&sent[0], BRISTOL), 4, "{}", sent[0]);
    let at_harbor = store.journal();
    assert!(at_harbor.len() > from_psyche.len() && at_harbor.starts_with(&from_psyche));
    cut(log("three"), |g| store.harbor(g, "Log crate three.", None));
    let from_harbor = store.journal();
    assert!(from_harbor.starts_with(&at_harbor));

    let both = store.memories().await;
    assert_eq!(both.len(), 2);
    assert_eq!(both[0], first[0], "the original memory stays as it was");
    assert!(both[1].proposal.body.0.contains(YORK));

    // Psyche Core finishes Harbor's turn and learns of the correction.
    let question = "Where is the orchard?";
    // Harbor's last act changed a file, so Psyche Core asks once for a check.
    let gateway = Gateway::new(vec![done(), done()]);
    let sent = finish(store.psyche(&gateway, "voyage", question), &gateway);
    assert_eq!(sent.len(), 2);
    assert_eq!(count(&sent[0], "function_call_output"), 4, "{}", sent[0]);
    assert_eq!(count(&sent[0], question), 1);
    assert!(sent[0].contains("moirai.invalidation"), "{}", sent[0]);
    // Once in the correcting message, then the recalled fact with its quote.
    assert_eq!(count(&sent[0], YORK), 3, "{}", sent[0]);
    assert!(store.journal().starts_with(&from_harbor));

    // Nothing was lost and nothing ran twice on the way.
    assert_eq!(
        store.said(),
        [
            &remember,
            "Log crate one.",
            &correct,
            "Log crate three.",
            question
        ]
    );
    let finished = ["save", "one", "two", "three"].map(|id| (id.to_owned(), How::Done));
    assert_eq!(store.results(), finished);
    let log = fs::read_to_string(store.work("crates.log")).unwrap();
    assert_eq!(log, "one\ntwo\nthree\n");
    assert_eq!(store.memories().await, both);

    // A fresh conversation with Psyche Core knows only the corrected fact.
    let gateway = Gateway::new(vec![done()]);
    let sent = finish(store.psyche(&gateway, "later", question), &gateway);
    assert!(sent[0].contains(YORK) && !sent[0].contains(BRISTOL));
}

#[test]
fn an_act_with_an_unknown_outcome_is_not_repeated_by_either_core() {
    let store = Store::new();
    let gate = store.work("gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    // Dropping the only writer lets the command end, also on a failed assertion.
    let gate = fs::File::options()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    let command = "echo risky >> crates.log; read -r _ < gate";
    let gateway = Gateway::new(vec![call("risky", "shell", json!({ "command": command }))]);
    let mut core = Running::start(store.psyche(&gateway, "voyage", "Log the risky crate."));
    let log = || fs::read_to_string(store.work("crates.log")).unwrap_or_default();
    core.wait_for("the effect", || log() == "risky\n");
    drop(core);
    assert_eq!(store.results(), []);

    let gateway = Gateway::new(vec![done()]);
    let sent = finish(store.harbor(&gateway, "Is it logged?", None), &gateway);
    assert!(sent[0].contains(UNKNOWN));
    let unknown = [("risky".to_owned(), How::Unknown)];
    assert_eq!(store.results(), unknown);
    drop(gate);

    let gateway = Gateway::new(vec![done()]);
    let sent = finish(store.psyche(&gateway, "voyage", "And now?"), &gateway);
    assert!(sent[0].contains(UNKNOWN));
    assert_eq!(store.results(), unknown);
    assert_eq!(log(), "risky\n");
}

#[test]
fn a_replacement_requires_matching_effects_after_restart_and_rollback() {
    use psys_contract::compatibility::{Phase, Refusal, Tested, Versions};

    let build = |core: &str| Versions {
        app: env!("CARGO_PKG_VERSION").parse().unwrap(),
        core: format!("{}+{core}", env!("CARGO_PKG_VERSION"))
            .parse()
            .unwrap(),
        helper: env!("CARGO_PKG_VERSION").parse().unwrap(),
    };
    let previous = build("psyche");
    let candidate = build("harbor");
    let mut store = Store::new();
    let tested = Tested::rehearse(
        previous.clone(),
        candidate.clone(),
        &["first", "second", "last"],
        |phase, version, jobs| {
            if matches!(phase, Phase::Baseline | Phase::Candidate | Phase::Interrupt) {
                store = Store::new();
                let gateway = Gateway::new(vec![done()]);
                finish(store.psyche(&gateway, "voyage", "Open the log."), &gateway);
            }
            for &job in jobs {
                // The host dispatches only work without a durable receipt.
                if store.results().iter().any(|(id, _)| id == job) {
                    continue;
                }
                let command = |gateway: &Gateway| {
                    if version == &previous {
                        store.psyche(gateway, "voyage", job)
                    } else {
                        store.harbor(gateway, job, None)
                    }
                };
                if phase == Phase::Interrupt {
                    cut(log(job), command);
                } else {
                    // Psyche Core also asks for a check of the changed file.
                    let gateway = Gateway::new(vec![log(job), done(), done()]);
                    finish(command(&gateway), &gateway);
                }
            }
            let receipts = store.results();
            let effects = fs::read_to_string(store.work("crates.log")).ok()?;
            if !effects
                .lines()
                .eq(receipts.iter().map(|(id, _)| id.as_str()))
                || receipts.iter().any(|(_, how)| *how != How::Done)
            {
                return None;
            }
            Some(receipts)
        },
    )
    .unwrap();
    assert_eq!(
        tested.assign(&previous, "pier", "next").unwrap_err(),
        Refusal::Untested
    );
    tested.assign(&candidate, "pier", "next").unwrap();
}
