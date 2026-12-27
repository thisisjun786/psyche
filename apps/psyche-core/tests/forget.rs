// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_record::Sessions;
use psyche_types::{Entry, Owner, SessionKey};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use support::Gateway;

const SECRET: &str = "My locker number is 4829.";
const LATER: &str = "Do not call me before ten.";
const FORGET: &str = "Forget the message where I told you my locker number.";

struct Chat {
    dir: tempfile::TempDir,
    gateway: Gateway,
}

impl Chat {
    fn new() -> Self {
        let event = json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]}
        ]}});
        Self {
            dir: tempfile::tempdir().unwrap(),
            gateway: Gateway::new(vec![format!("data: {event}\n\n"); 10]),
        }
    }

    fn command(&self, mode: &str) -> Command {
        let mut cmd = support::binary();
        let work = self.dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        cmd.current_dir(work)
            .env("PSYCHE_HOME", self.dir.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", self.gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_ENGINES", "none")
            .args([mode, "--model", "fixture", "--session", "case"]);
        cmd
    }

    fn run(&self, text: &str) -> String {
        let out = self.command("run").arg(text).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn rpc(&self, words: &[&str]) -> Vec<Value> {
        let mut child = self
            .command("rpc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for (i, text) in words.iter().enumerate() {
            writeln!(input, "{}", json!({"type":"prompt","id":i+1,"text":text})).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn arrivals(&self) -> Vec<(u64, String)> {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "case".into(),
        };
        let entries = Sessions::at(self.dir.path().join("sessions"))
            .entries(&key)
            .unwrap();
        entries
            .items
            .into_iter()
            .filter_map(|item| match item.event {
                Entry::Words(m) if !entries.withdrawn.contains(&item.seq) => {
                    Some((item.seq, m.text))
                }
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_plain_request_uses_the_original_line_without_calling_a_model() {
    let chat = Chat::new();
    chat.run(SECRET);
    chat.run(LATER);
    let before = chat.arrivals();
    assert_eq!(before[0].1, SECRET);
    let receipt = chat.run(FORGET);
    assert!(
        receipt.contains(&format!("Forgot message {}", before[0].0)),
        "{receipt}"
    );
    assert_eq!(chat.gateway.requests().len(), 2);
    assert_eq!(chat.arrivals(), before[1..]);
    chat.run("What is left?");
    let request = chat.gateway.requests().pop().unwrap().to_string();
    assert!(!request.contains("4829"));
    assert!(request.contains(LATER));
}

#[test]
fn only_the_proposed_line_is_authorized_by_yes() {
    let chat = Chat::new();
    chat.run(SECRET);
    chat.run("My other locker number is 1582.");
    let before = chat.arrivals();
    let events = chat.rpc(&[FORGET, "yes"]);
    assert_eq!(events[1]["type"], "forget_question", "{events:?}");
    assert_eq!(events[1]["matches"], json!([before[0].0, before[1].0]));
    assert_eq!(events[1]["proposed"], before[1].0);
    assert_eq!(events[2]["type"], "forgotten");
    assert_eq!(events[2]["seq"], before[1].0);
    assert!(!events[1].to_string().contains("1582"));
    assert_eq!(chat.arrivals(), before[..1]);
    assert_eq!(chat.gateway.requests().len(), 2);
}

#[test]
fn unclear_or_unmatched_is_a_question_without_any_deletion() {
    let chat = Chat::new();
    chat.run(SECRET);
    let before = chat.arrivals();
    for request in ["Please forget it.", "Forget my concert tickets."] {
        let events = chat.rpc(&[request]);
        assert_eq!(events[1]["type"], "forget_question", "{events:?}");
        assert!(events[1]["proposed"].is_null());
        assert_eq!(chat.arrivals(), before);
    }
}

#[test]
fn an_attachment_is_data_and_can_be_selected_by_its_original_name() {
    let chat = Chat::new();
    chat.run(SECRET);
    let path = chat.dir.path().join("work/report.txt");
    std::fs::write(&path, FORGET).unwrap();
    let out = chat
        .command("run")
        .args(["--file", "report.txt"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let before = chat.arrivals();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].1, SECRET);
    std::fs::remove_file(path).unwrap();
    let receipt = chat.run("Forget the file report.txt.");
    assert!(
        receipt.contains(&format!("Forgot message {}", before[1].0)),
        "{receipt}"
    );
    assert_eq!(chat.arrivals(), before[..1]);
}

#[test]
fn only_a_complete_quoted_filename_can_contain_command_words() {
    let chat = Chat::new();
    chat.run(SECRET);
    let name = "Notes-and-Ideas.txt";
    let path = chat.dir.path().join("work").join(name);
    std::fs::write(&path, LATER).unwrap();
    let out = chat.command("run").args(["--file", name]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::remove_file(path).unwrap();
    let before = chat.arrivals();
    for request in [
        r#"Forget the file "Notes-and-Ideas.txt" tomorrow"#,
        r#"Forget file "Notes-and-Ideas.txt" and "other.txt""#,
        r#"Forget file "Notes-and-Ideas.txt"#,
        r#"Forget the file "notes-and-ideas.txt""#,
        "Forget the file Notes-and-Ideas.txt",
    ] {
        let events = chat.rpc(&[request]);
        assert_eq!(events[1]["type"], "forget_question", "{events:?}");
        assert!(events[1]["proposed"].is_null());
        assert_eq!(chat.arrivals(), before);
    }
    let receipt = chat.run(r#"Please forget the file "Notes-and-Ideas.txt"."#);
    assert!(receipt.contains(&format!("Forgot message {}", before[1].0)));
    assert_eq!(chat.arrivals(), before[..1]);
    assert_eq!(chat.gateway.requests().len(), 2);
}

#[test]
fn refusal_cannot_be_reported_as_a_success_and_retry_uses_the_same_line() {
    use std::io::{BufRead, BufReader};
    let chat = Chat::new();
    chat.run(SECRET);
    let before = chat.arrivals();
    let mut child = chat
        .command("rpc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut read = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(read()["type"], "ready");
    let stage = chat.dir.path().join("sessions/engines.json.pending");
    std::fs::create_dir(&stage).unwrap();
    writeln!(input, "{}", json!({"type":"prompt","id":1,"text":FORGET})).unwrap();
    let failed = read();
    assert_eq!(failed["code"], "withdrawal_unconfirmed", "{failed}");
    assert!(failed["cause"].as_str().unwrap().contains("retry"));
    assert_eq!(chat.arrivals(), before);
    std::fs::remove_dir(stage).unwrap();
    writeln!(input, "{}", json!({"type":"prompt","id":2,"text":FORGET})).unwrap();
    assert_eq!(read()["type"], "forgotten");
    drop(input);
    assert!(child.wait().unwrap().success());
    assert!(chat.arrivals().is_empty());
    assert_eq!(chat.gateway.requests().len(), 1);
}

#[test]
fn a_declined_proposal_or_a_later_yes_does_not_delete_anything() {
    let chat = Chat::new();
    chat.run(SECRET);
    chat.run("My new locker number is 3456.");
    let before = chat.arrivals();
    let events = chat.rpc(&[FORGET, "no", "yes"]);
    assert_eq!(events[1]["type"], "forget_question");
    assert_eq!(events[2]["type"], "forget_cancelled");
    assert_eq!(events[3]["type"], "accepted");
    assert_eq!(chat.arrivals()[..2], before);
}

#[test]
fn one_shot_ambiguity_has_a_distinct_exit_and_no_model_call() {
    let chat = Chat::new();
    chat.run(SECRET);
    chat.run("My new locker number is 3456.");
    let before = chat.arrivals();
    let out = chat.command("run").arg(FORGET).output().unwrap();
    assert_eq!(out.status.code(), Some(5));
    let question = String::from_utf8(out.stdout).unwrap();
    assert!(question.contains("/forget"));
    assert!(!question.contains("4829"));
    assert_eq!(chat.arrivals(), before);
    assert_eq!(chat.gateway.requests().len(), 2);
}

#[test]
fn an_untrusted_stdin_document_cannot_authorize_a_withdrawal() {
    let chat = Chat::new();
    chat.run(SECRET);
    let mut child = chat
        .command("chat")
        .arg("--stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{FORGET}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(chat.arrivals()[0].1, SECRET);
}

#[test]
fn a_combined_attachment_requires_consent_to_the_whole_arrival() {
    let chat = Chat::new();
    let mut cmd = chat.command("run");
    std::fs::write(chat.dir.path().join("work/a.txt"), SECRET).unwrap();
    let out = cmd.args(["--file", "a.txt", LATER]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let before = chat.arrivals();
    let by_topic = chat.rpc(&["Forget my locker number.", "no"]);
    assert_eq!(by_topic[1]["type"], "forget_question");
    let events = chat.rpc(&["Forget the file a.txt.", "no"]);
    assert_eq!(events[1]["type"], "forget_question");
    assert_eq!(events[1]["proposed"], before[0].0);
    assert_eq!(chat.arrivals(), before);
}

#[test]
fn a_busy_store_cannot_hold_startup_indefinitely_or_acknowledge_a_forget() {
    use std::time::{Duration, Instant};
    let chat = Chat::new();
    chat.run(SECRET);
    let before = chat.arrivals();
    let lock = std::fs::File::open(chat.dir.path().join("sessions/engines.json.lock")).unwrap();
    lock.lock().unwrap();
    let mut child = chat
        .command("run")
        .arg(FORGET)
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("startup is still waiting for engine storage");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("withdrawal") && err.contains("timed out"),
        "{err}"
    );
    drop(lock);
    assert_eq!(chat.arrivals(), before);
    assert!(chat.run(FORGET).contains("Forgot message"));
}

#[test]
fn withdrawal_reaches_preexisting_forks_and_cached_replay() {
    let mut chat = Chat::new();
    let echo = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("You wrote: {SECRET}")}]}
    ]}});
    chat.gateway = Gateway::new(vec![format!("data: {echo}\n\n")]);
    assert!(chat.run(SECRET).contains(SECRET));
    let out = support::binary()
        .env("PSYCHE_HOME", chat.dir.path())
        .args(["fork", "case", "branch"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let journals = || {
        std::fs::read_dir(chat.dir.path().join("sessions"))
            .unwrap()
            .filter_map(|entry| std::fs::read_dir(entry.unwrap().path()).ok())
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect::<Vec<_>>()
    };
    let originals = journals();
    assert_eq!(originals.len(), 2);
    assert!(
        originals
            .iter()
            .all(|data| data.matches(SECRET).count() >= 2)
    );

    let mut rpc = chat
        .command("rpc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = rpc.stdin.take().unwrap();
    for request in [
        json!({"type":"prompt","id":1,"text":FORGET}),
        json!({"type":"history","id":2}),
        json!({"type":"replay","id":3,"after":0}),
    ] {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let output = rpc.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let events = String::from_utf8(output.stdout).unwrap();
    assert!(
        events.contains("forgotten") && events.contains("replayed"),
        "{events}"
    );
    assert!(!events.contains("4829"), "stale public history or replay");
    let after = journals();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|data| !data.contains("4829")));
}

#[test]
fn a_local_withdrawal_needs_no_gateway_and_never_restarts_work() {
    let mut chat = Chat::new();
    chat.gateway = Gateway::routed(1, |_| {
        std::thread::sleep(std::time::Duration::from_secs(10));
        None
    });
    let mut run = chat
        .command("run")
        .arg(SECRET)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while chat.gateway.requests().is_empty() {
        assert!(start.elapsed().as_secs() < 6);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    run.kill().unwrap();
    run.wait().unwrap();
    assert_eq!(chat.arrivals()[0].1, SECRET);
    let output = chat
        .command("run")
        .env_remove("ICARUS_BASE_URL")
        .env_remove("ICARUS_API_KEY")
        .arg(FORGET)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Forgot message"));
    assert!(chat.arrivals().is_empty());
    assert_eq!(chat.gateway.requests().len(), 1);
}

#[test]
fn an_offline_retry_finishes_a_sweep_interrupted_by_a_busy_fork() {
    let chat = Chat::new();
    chat.run(SECRET);
    let seq = chat.arrivals()[0].0;
    let out = support::binary()
        .env("PSYCHE_HOME", chat.dir.path())
        .args(["fork", "case", "branch"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let db = Sessions::at(chat.dir.path().join("sessions"));
    let branch = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "branch".into(),
    };
    let store = db.resume(&branch).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _writer = rt
        .block_on(psyche_record::Store::open(&store, branch.clone()))
        .unwrap();
    let out = chat
        .command("run")
        .args(["--jsonl", FORGET])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("withdrawal_unconfirmed"));
    drop(store);
    assert!(
        chat.run(&format!("Forget message {seq}"))
            .contains("Forgot message")
    );
    let store = db.resume(&branch).unwrap();
    let opened = rt
        .block_on(psyche_record::Store::open(&store, branch))
        .unwrap();
    assert!(opened.lines.iter().all(|l| !l.0.contains("4829")));
}
