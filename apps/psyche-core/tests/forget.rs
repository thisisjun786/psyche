// SPDX-License-Identifier: AGPL-3.0-only
#[path = "support/postgres.rs"]
mod postgres;
mod support;

use psys_session_journal::Sessions;
use psys_types::{Entry, Owner, SessionKey};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use support::Gateway;

const SECRET: &str = "My locker number is 4829.";
const LATER: &str = "Do not call me before ten.";
/// The first message of every conversation here has this number.
const FORGET: &str = "Forget message 2.";
/// This can name several messages, and it always asks.
const FORGET_FILE: &str = "Forget the file locker.txt.";

struct Chat {
    dir: tempfile::TempDir,
    gateway: Gateway,
}

fn reply(text: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    format!("data: {event}\n\n")
}

impl Chat {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            gateway: Gateway::new(vec![reply("DONE"); 12]),
        }
    }

    fn command(&self, mode: &str) -> Command {
        self.command_in("case", mode)
    }

    fn command_in(&self, session: &str, mode: &str) -> Command {
        let mut cmd = support::binary();
        let work = self.dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        cmd.current_dir(work)
            .env("PSYCHE_HOME", self.dir.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", self.gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_ENGINES", "none")
            .args([mode, "--model", "fixture", "--session", session]);
        cmd
    }

    fn run(&self, text: &str) -> String {
        let out = self.command("run").arg(text).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Say something in a file of always the same name.
    fn give(&self, text: &str) {
        std::fs::create_dir_all(self.dir.path().join("work")).unwrap();
        std::fs::write(self.dir.path().join("work/locker.txt"), text).unwrap();
        let mut command = self.command("run");
        let out = command.args(["--file", "locker.txt"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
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

    /// Begin a withdrawal that the engine store then refuses.
    fn interrupted_forget(&self) {
        use std::io::{BufRead, BufReader};
        let mut child = self
            .command("rpc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.next().unwrap().unwrap().contains("ready"));
        let stage = self.dir.path().join("sessions/engines.json.pending");
        std::fs::create_dir(&stage).unwrap();
        writeln!(input, "{}", json!({"type":"prompt","id":1,"text":FORGET})).unwrap();
        let reply = lines.next().unwrap().unwrap();
        assert!(reply.contains("withdrawal_unconfirmed"), "{reply}");
        std::fs::remove_dir(&stage).unwrap();
        drop(input);
        child.wait().unwrap();
    }

    fn arrivals(&self) -> Vec<(u64, String)> {
        self.arrivals_in(&Sessions::at(self.dir.path().join("sessions")))
    }

    fn arrivals_in(&self, sessions: &Sessions) -> Vec<(u64, String)> {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "case".into(),
        };
        let entries = sessions.entries(&key).unwrap();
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
fn a_withdrawn_message_stays_out_of_a_shortened_fork() {
    let chat = Chat::new();
    chat.run(LATER);
    let out = support::binary()
        .env("PSYCHE_HOME", chat.dir.path())
        .args(["fork", "case", "branch"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let run = |text: &str| {
        let out = chat.command_in("branch", "run").arg(text).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    run(SECRET);
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "branch".into(),
    };
    let sessions = Sessions::at(chat.dir.path().join("sessions"));
    let entries = sessions.entries(&key).unwrap();
    let said = entries
        .items
        .iter()
        .find(|item| matches!(&item.event, Entry::Words(said) if said.text == SECRET));
    let forget = format!("Forget message {}.", said.unwrap().seq);
    assert!(run(&forget).contains("Forgot message"));
    let mut child = chat
        .command_in("branch", "chat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "/shorten Keep the schedule.").unwrap();
    assert!(child.wait().unwrap().success());
    run("What is left?");
    let request = chat.gateway.requests().pop().unwrap().to_string();
    assert!(request.contains("Keep the schedule."), "{request}");
    assert!(
        !request.contains(psys_session_journal::WITHDRAWN),
        "{request}"
    );
    assert!(!request.contains("4829"), "{request}");
}

#[test]
fn only_the_proposed_line_is_authorized_by_yes() {
    let chat = Chat::new();
    chat.give(SECRET);
    chat.give("My other locker number is 1582.");
    let before = chat.arrivals();
    let events = chat.rpc(&[FORGET_FILE, "yes"]);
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
fn a_number_without_a_message_is_a_question_without_any_deletion() {
    let chat = Chat::new();
    chat.run(SECRET);
    let before = chat.arrivals();
    let events = chat.rpc(&["Forget message 9000."]);
    assert_eq!(events[1]["type"], "forget_question", "{events:?}");
    assert!(events[1]["proposed"].is_null());
    assert_eq!(chat.arrivals(), before);
}

#[test]
fn an_everyday_sentence_that_says_forget_reaches_the_model_and_deletes_nothing() {
    const PLAN: &str = "Add a cache to report.rs and keep the message queue.";
    let sentences = [
        "Forget the cache.",
        "Forget about the cache for now.",
        "Please forget the message queue.",
        "Forget it.",
        "Forget the file report.rs.",
        "Forget what I said about the cache, use Redis.",
        // The example of decision 0001, also about what a message here says.
        "Forget what I told you about the audition.",
        "Forget what I told you about the cache.",
        "Delete my message about the message queue.",
        // "Forget the message where I said cache."
        "cache \u{b9d0}\u{d55c} \u{ba54}\u{c2dc}\u{c9c0} \u{c78a}\u{c5b4}\u{c918}.",
    ];
    // One message at a time, and a conversation that stays open.
    let chat = Chat::new();
    chat.run(PLAN);
    for text in sentences {
        assert!(chat.run(text).contains("DONE"), "{text}");
    }
    let words = |chat: &Chat| -> Vec<_> {
        let arrivals = chat.arrivals().into_iter();
        arrivals.map(|(_, text)| text).collect()
    };
    let all = [&[PLAN], &sentences[..]].concat();
    assert_eq!(words(&chat), all);
    let sent = chat.gateway.requests();
    assert_eq!(sent.len(), all.len());
    for (request, text) in sent.iter().zip(&all) {
        assert!(request.to_string().contains(text), "{request}");
    }

    let chat = Chat::new();
    chat.run(PLAN);
    for (at, text) in sentences.iter().enumerate() {
        let events = chat.rpc(&[text]);
        let said = |kind: &str| events.iter().any(|event| event["type"] == kind);
        assert!(
            said("accepted") && !said("forget_question"),
            "{text}: {events:?}"
        );
        assert_eq!(words(&chat), all[..at + 2]);
    }

    // The same in the line by line chat.
    let chat = Chat::new();
    chat.run(PLAN);
    let mut child = chat
        .command("chat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{}", sentences[0]).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("DONE"));
    assert_eq!(words(&chat), all[..2]);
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
    // To leave a file alone is said in the same words, so it asks first.
    let events = chat.rpc(&["Forget the file report.txt.", "no"]);
    assert_eq!(events[1]["matches"], json!([before[1].0]), "{events:?}");
    assert_eq!(chat.arrivals(), before);
    let events = chat.rpc(&["Forget the file report.txt.", "yes"]);
    assert_eq!(events[2]["seq"], before[1].0, "{events:?}");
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
    ] {
        // These are for the model, and a yes after them confirms nothing.
        let events = chat.rpc(&[request]);
        assert_eq!(events[1]["type"], "accepted", "{events:?}");
        assert_eq!(chat.arrivals()[..2], before);
    }
    let sent = chat.gateway.requests().len();
    let named = r#"Please forget the file "Notes-and-Ideas.txt"."#;
    let events = chat.rpc(&[named, "yes"]);
    assert_eq!(events[2]["seq"], before[1].0, "{events:?}");
    assert!(chat.arrivals().iter().all(|(seq, _)| *seq != before[1].0));
    assert_eq!(chat.gateway.requests().len(), sent);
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
    chat.give(SECRET);
    chat.give("My new locker number is 3456.");
    let before = chat.arrivals();
    let events = chat.rpc(&[FORGET_FILE, "no", "yes"]);
    assert_eq!(events[1]["type"], "forget_question");
    assert_eq!(events[2]["type"], "forget_cancelled");
    assert_eq!(events[3]["type"], "accepted");
    assert_eq!(chat.arrivals()[..2], before);
}

#[test]
fn one_shot_ambiguity_has_a_distinct_exit_and_no_model_call() {
    let chat = Chat::new();
    chat.give(SECRET);
    chat.give("My new locker number is 3456.");
    let before = chat.arrivals();
    let out = chat.command("run").arg(FORGET_FILE).output().unwrap();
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
    // A four-digit substring also occurs in random journal IDs and timestamps.
    const SECRET: &str = "My locker number is 4829-3246-7501.";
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
    assert!(
        !events.contains("4829-3246-7501"),
        "stale public history or replay"
    );
    let after = journals();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|data| !data.contains("4829-3246-7501")));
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
        .block_on(psys_session_journal::Store::open(&store, branch.clone()))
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
        .block_on(psys_session_journal::Store::open(&store, branch))
        .unwrap();
    assert!(opened.lines.iter().all(|l| !has_locker_number(&l.0)));
}

// A record's timestamp can contain the same four digits by chance.
fn has_locker_number(line: &str) -> bool {
    line.split(|c: char| !c.is_ascii_digit())
        .any(|n| n == "4829")
}

#[test]
fn both_matches_are_named_and_a_question_or_wish_erases_nothing() {
    let chat = Chat::new();
    chat.give(SECRET);
    chat.give("My other locker number is 1582.");
    let before = chat.arrivals();
    let events = chat.rpc(&[FORGET_FILE]);
    let question = events
        .iter()
        .find(|e| e["type"] == "forget_question")
        .unwrap();
    assert_eq!(question["matches"], json!([before[0].0, before[1].0]));
    assert_eq!(chat.arrivals(), before);
    // Past events, plans, negations and quotations go to the model as words.
    for words in [
        "I forgot my locker number.",
        "Don't forget my locker number.",
        "She said, \"Forget my locker number.\"",
    ] {
        chat.run(words);
        assert_eq!(chat.arrivals()[0], before[0], "{words}");
    }
}

#[test]
fn a_withdrawal_that_did_not_finish_stays_visible_until_it_is_verified() {
    let chat = Chat::new();
    chat.run(SECRET);
    let seq = chat.arrivals()[0].0;
    chat.interrupted_forget();
    for _ in 0..2 {
        let events = chat.rpc(&[]);
        let notice = events[1]["scope"].as_str().unwrap();
        assert!(
            notice.contains(&format!("message {seq} was requested but not completed")),
            "{notice}"
        );
        // This folder never used PostgreSQL. A local note proves no copy there.
        assert!(!notice.contains("PostgreSQL"), "{notice}");
    }
    assert!(chat.run(FORGET).contains("Forgot message"));
    assert_eq!(
        chat.rpc(&[]).len(),
        1,
        "a finished removal is not reported again"
    );
}

#[test]
fn a_missing_origin_cannot_verify_or_clear_a_forks_pending_withdrawal() {
    let chat = Chat::new();
    let out = chat
        .command_in("origin", "run")
        .arg(SECRET)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let origin = std::fs::read_dir(chat.dir.path().join("sessions"))
        .unwrap()
        .filter_map(|entry| std::fs::read_dir(entry.unwrap().path()).ok())
        .flatten()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let out = support::binary()
        .env("PSYCHE_HOME", chat.dir.path())
        .args(["fork", "origin", "case"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let seq = chat.arrivals()[0].0;
    chat.interrupted_forget();

    let saved = chat.dir.path().join("saved-origin");
    std::fs::rename(&origin, &saved).unwrap();
    let events = chat.rpc(&[]);
    assert!(
        !events
            .iter()
            .any(|event| event.to_string().contains("is now verified")),
        "{events:?}"
    );

    // Restoring the original makes the still-unfinished request observable again.
    std::fs::rename(saved, origin).unwrap();
    let events = chat.rpc(&[]);
    assert!(
        events[1]["scope"]
            .as_str()
            .unwrap()
            .contains(&format!("message {seq} was requested but not completed")),
        "{events:?}"
    );
}

#[test]
fn a_confirmed_but_unfinished_withdrawal_is_reported_as_verified_once() {
    let chat = Chat::new();
    chat.run(SECRET);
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
    let writer = rt
        .block_on(psys_session_journal::Store::open(&store, branch.clone()))
        .unwrap();
    let out = chat.command("run").arg(FORGET).output().unwrap();
    assert!(!out.status.success());
    drop(writer);
    drop(store);
    let events = chat.rpc(&[]);
    assert!(
        events[1]["scope"]
            .as_str()
            .unwrap()
            .contains("is now verified"),
        "{events:?}"
    );
    assert_eq!(chat.rpc(&[]).len(), 1);
}

#[test]
fn an_unreachable_store_is_explained_without_inventing_a_queued_removal() {
    let chat = Chat::new();
    chat.run(SECRET);
    let sessions = chat.dir.path().join("sessions");
    let before = chat.arrivals();
    // The folder was bound to PostgreSQL, and that server is not available.
    std::fs::write(sessions.join("engines.postgres"), r#"["id","token"]"#).unwrap();
    let forget = || {
        let out = chat.command("run").arg(FORGET).output().unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    let cause = forget();
    for part in [
        "A copy may remain",
        "cannot be verified",
        "PSYCHE_SEAT_POSTGRES",
        "was not queued",
    ] {
        assert!(cause.contains(part), "{part}: {cause}");
    }
    assert!(!cause.contains("requested earlier"), "{cause}");
    assert_eq!(chat.arrivals(), before);
    // Once an attempt has been recorded, the report includes it.
    std::fs::remove_file(sessions.join("engines.postgres")).unwrap();
    chat.interrupted_forget();
    std::fs::write(sessions.join("engines.postgres"), r#"["id","token"]"#).unwrap();
    assert!(forget().contains("requested earlier and is still unverified"));
    let out = chat.command("run").arg("Hello").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("A copy may remain"));
}

#[test]
#[ignore = "requires an isolated local PostgreSQL test database"]
fn reconnecting_the_store_finishes_and_verifies_a_pending_removal() {
    use std::io::{BufRead, BufReader};
    let (setting, switch) = postgres::route();
    let chat = Chat::new();
    let command = |mode: &str| {
        let mut cmd = chat.command(mode);
        cmd.env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", &setting);
        cmd
    };
    let out = command("run").arg(SECRET).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stored = support::stored::sessions(&setting, &chat.dir.path().join("sessions"));
    let seq = chat.arrivals_in(&stored)[0].0;
    drop(stored);
    let mut child = command("rpc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.next().unwrap().unwrap().contains("ready"));
    // The conversation can be read, but the ledger takes no withdrawal.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let held = runtime.block_on(async {
        let connected = tokio_postgres::connect(&setting, tokio_postgres::NoTls).await;
        let (db, driver) = connected.unwrap();
        tokio::spawn(driver);
        db.batch_execute("BEGIN; LOCK TABLE psyche_seat.sources IN EXCLUSIVE MODE")
            .await
            .unwrap();
        db
    });
    writeln!(input, "{}", json!({"type":"prompt","id":1,"text":FORGET})).unwrap();
    let reply = lines.next().unwrap().unwrap();
    assert!(
        reply.contains("withdrawal_unconfirmed") && reply.contains("A copy may remain"),
        "{reply}"
    );
    drop(held);
    switch(false);
    writeln!(input, "{}", json!({"type":"prompt","id":2,"text":FORGET})).unwrap();
    let reply = lines.next().unwrap().unwrap();
    assert!(reply.contains("did not answer"), "{reply}");
    drop(input);
    child.wait().unwrap();

    let out = command("run").arg(FORGET).output().unwrap();
    assert!(!out.status.success());
    let cause = String::from_utf8(out.stderr).unwrap();
    assert!(
        cause.contains(&format!("message {seq} was requested earlier"))
            && cause.contains("cannot be verified"),
        "{cause}"
    );
    switch(true);
    let ready = || {
        let out = command("rpc").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(ready().contains("requested but not completed"));
    let out = command("run").arg(FORGET).output().unwrap();
    let receipt = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success() && receipt.contains("PostgreSQL store confirmed it"),
        "{receipt}"
    );
    assert!(!ready().contains("privacy_notice"));
    let stored = support::stored::sessions(&setting, &chat.dir.path().join("sessions"));
    assert!(chat.arrivals_in(&stored).is_empty());
}

#[test]
fn a_reply_that_repeated_only_the_code_loses_it_with_the_message() {
    let mut chat = Chat::new();
    let echo = |text: &str| {
        let event = json!({"type":"response.completed","response":{"output":[
            {"type":"reasoning","summary":[{"type":"summary_text","text":text}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
        ]}});
        format!("data: {event}\n\n")
    };
    // The model can also put the code in a tool call that is refused.
    let call = json!({"type":"response.completed","response":{"output":[
        {"type":"function_call","call_id":"c1","name":"shell",
            "arguments":json!({"command":"grep 48290173 ."}).to_string()}
    ]}});
    let replies = vec![
        format!("data: {call}\n\n"),
        echo("Noted, 48290173 it is."),
        echo("Order 77120945 is on its way."),
        echo("OK"),
    ];
    chat.gateway = Gateway::new(replies);
    chat.command("run")
        .arg("My locker number is 48290173.")
        .output()
        .unwrap();
    chat.run("My order is 77120945.");
    chat.run(FORGET);
    chat.run("What do you know?");
    let request = chat.gateway.requests().pop().unwrap().to_string();
    assert!(!request.contains("48290173"), "{request}");
    assert!(
        request.contains("Order 77120945 is on its way."),
        "{request}"
    );
    let sessions = std::fs::read_dir(chat.dir.path().join("sessions")).unwrap();
    for folder in sessions.filter_map(|e| std::fs::read_dir(e.unwrap().path()).ok()) {
        for file in folder {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            assert!(!text.contains("48290173"));
        }
    }
}

#[test]
fn a_short_code_leaves_tool_calls_but_not_an_unrelated_conversation() {
    let mut chat = Chat::new();
    let item = |item: Value| {
        let event = json!({"type":"response.completed","response":{"output":[item]}});
        format!("data: {event}\n\n")
    };
    let say = |text: &str| {
        item(json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":text}]}))
    };
    chat.gateway = Gateway::new(vec![
        say("Use port 4829 for the server."),
        item(json!({"type":"function_call","call_id":"c1","name":"shell",
            "arguments":json!({"command":"grep 4829 ."}).to_string()})),
        say("Noted."),
        say("OK"),
    ]);
    let other = chat
        .command_in("unrelated", "run")
        .arg("Which port?")
        .output()
        .unwrap();
    assert!(other.status.success(), "{other:?}");
    chat.command("run").arg(SECRET).output().unwrap();
    assert!(chat.run(FORGET).contains("Forgot message"));
    let db = Sessions::at(chat.dir.path().join("sessions"));
    let entries = |name: &str| {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: name.into(),
        };
        format!("{:?}", db.entries(&key).unwrap().items)
    };
    let case = entries("case");
    assert!(!has_locker_number(&case), "{case}");
    assert!(entries("unrelated").contains("Use port 4829 for the server."));
}

#[test]
fn a_code_passed_to_a_helper_leaves_its_task_with_the_message() {
    let mut chat = Chat::new();
    let event = |item: Value| {
        let event = json!({"type":"response.completed","response":{"output":[item]}});
        format!("data: {event}\n\n")
    };
    let done = || {
        event(json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"DONE"}]}))
    };
    let task = json!({"name":"runner","folder":".","tools":["read"],
        "task":"Look up code 48290173 in the list."});
    chat.gateway = Gateway::new(vec![
        event(
            json!({"type":"function_call","call_id":"c1","name":"delegate",
            "arguments":task.to_string()}),
        ),
        done(),
        done(),
    ]);
    let out = chat
        .command("run")
        .args(["--allow", "delegate,read"])
        .arg("My locker number is 48290173.")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let holding = || {
        let sessions = std::fs::read_dir(chat.dir.path().join("sessions")).unwrap();
        sessions
            .filter_map(|e| std::fs::read_dir(e.unwrap().path()).ok())
            .flatten()
            .filter(|file| {
                let text = std::fs::read(file.as_ref().unwrap().path()).unwrap();
                String::from_utf8_lossy(&text).contains("48290173")
            })
            .count()
    };
    assert!(holding() >= 2, "the helper has its own journal");
    assert!(chat.run(FORGET).contains("Forgot message"));
    assert_eq!(holding(), 0);
}
