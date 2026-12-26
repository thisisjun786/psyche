// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_types::Format;
use serde_json::json;
use std::{process::Command, sync::mpsc, time::Duration};
use support::Gateway;

fn binary() -> Command {
    if let Some(path) = std::env::var_os("PSYCHE_TEST_INSTALLED") {
        let mut cmd = Command::new(path);
        cmd.env_clear();
        cmd
    } else {
        support::binary()
    }
}

fn reply(format: Format, text: &str) -> String {
    let events = match format {
        Format::Messages => vec![
            json!({"type":"message_start","message":{}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ],
        Format::Responses => vec![json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
        ]}})],
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

struct Fixture {
    root: tempfile::TempDir,
    gateway: Gateway,
}

impl Fixture {
    fn new(replies: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        Self {
            root,
            gateway: Gateway::new(vec![reply(Format::Responses, "DONE"); replies]),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = binary();
        cmd.current_dir(self.root.path().join("work"))
            .env("PSYCHE_HOME", self.root.path());
        cmd
    }

    fn run(&self, session: &str) {
        let output = self
            .command()
            .env("ICARUS_BASE_URL", self.gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .args(["run", "--model", "fixture", "--session", session])
            .args(["--engines", "none", "Hello"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn fork(&self, target: &str, code: i32) {
        let output = self
            .command()
            .args(["fork", "source", target])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
    }
}

#[test]
fn fork_missing_source_is_a_session_error() {
    Fixture::new(0).fork("copy", 4);
}

#[test]
fn fork_unreadable_directory_is_a_session_error() {
    let fixture = Fixture::new(0);
    std::fs::write(fixture.root.path().join("sessions"), "not a directory").unwrap();
    fixture.fork("copy", 4);
}

#[tokio::test]
async fn fork_busy_source_is_a_session_error() {
    use psyche_outlets::Store;
    let fixture = Fixture::new(1);
    fixture.run("source");
    let db = psyche_record::Sessions::at(fixture.root.path().join("sessions"));
    let key = psyche_types::SessionKey {
        owner: psyche_types::Owner::new("psyche", "local", "core").unwrap(),
        name: "source".into(),
    };
    let lock = db.resume(&key).unwrap();
    lock.open(key).await.unwrap();
    fixture.fork("copy", 4);
    drop(lock);
    fixture.fork("copy", 0);
}

#[test]
fn fork_target_over_111_bytes_is_bad_input() {
    let fixture = Fixture::new(1);
    fixture.run("source");
    fixture.fork(&"a".repeat(111), 0);
    fixture.fork(&"a".repeat(112), 2);
}

#[test]
fn changed_guides_survive_a_fork_and_unchanged_reopens() {
    let fixture = Fixture::new(5);
    let guide = fixture.root.path().join("work/AGENTS.md");
    std::fs::write(&guide, "first-guide").unwrap();
    fixture.run("source");
    std::fs::write(&guide, "second-guide").unwrap();
    fixture.run("source");
    fixture.run("source");
    fixture.fork("copy", 0);
    fixture.run("copy");
    std::fs::write(&guide, "third-guide").unwrap();
    fixture.run("copy");
    let requests = fixture.gateway.requests();
    assert_eq!(requests.len(), 5);
    for (index, request) in requests.iter().enumerate() {
        let body = request.to_string();
        assert_eq!(body.matches("first-guide").count(), 1);
        assert_eq!(body.matches("second-guide").count(), usize::from(index > 0));
        assert_eq!(body.matches("third-guide").count(), usize::from(index == 4));
        assert_eq!(request["instructions"], requests[0]["instructions"]);
    }
}

#[test]
fn guide_move_is_visible_once_the_replacement_records_paths() {
    let fixture = Fixture::new(5);
    let root = fixture.root.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let parent = root.join("AGENTS.md");
    let child = root.join("work/AGENTS.md");
    std::fs::write(&parent, "opening-guide").unwrap();
    fixture.run("source");
    std::fs::rename(&parent, &child).unwrap();
    fixture.run("source");
    std::fs::write(&child, "same-text").unwrap();
    fixture.run("source");
    std::fs::rename(&child, &parent).unwrap();
    fixture.run("source");
    fixture.run("source");
    let counts: Vec<_> = fixture
        .gateway
        .requests()
        .iter()
        .map(|r| r.to_string().matches("Folder instructions updated").count())
        .collect();
    assert_eq!(counts, [0, 0, 1, 2, 2]);
}

#[test]
fn removed_guide_after_fork_is_recorded_once_before_new_work() {
    use psyche_types::{Entry, Owner, SessionKey};
    let fixture = Fixture::new(3);
    let guide = fixture.root.path().join("work/AGENTS.md");
    std::fs::write(&guide, "obsolete-guide").unwrap();
    fixture.run("source");
    fixture.fork("copy", 0);
    std::fs::remove_file(&guide).unwrap();
    fixture.run("copy");
    fixture.run("copy");
    let db = psyche_record::Sessions::at(fixture.root.path().join("sessions"));
    let entries = db
        .entries(&SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "copy".into(),
        })
        .unwrap();
    let mut order = Vec::new();
    for item in entries.items {
        match item.event {
            Entry::Words(_) => order.push("words"),
            Entry::Note(name, note) if name == "folder" => {
                if note.text == "obsolete-guide" {
                    order.push("opening");
                } else {
                    assert!(note.text.contains("Removed"), "{}", note.text);
                    order.push("removed");
                }
            }
            _ => {}
        }
    }
    assert_eq!(order, ["opening", "words", "removed", "words", "words"]);
}

fn reopen(format: Format, defaults: bool, kill: bool) {
    reopen_with_guide(format, defaults, kill, false);
}

#[test]
fn guide_change_after_kill_is_absent_from_retry_and_present_for_next_prompt() {
    reopen_with_guide(Format::Responses, false, true, true);
}

fn reopen_with_guide(format: Format, defaults: bool, kill: bool, change: bool) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (sent, bodies) = mpsc::channel();
    let (release, killed) = mpsc::channel();
    let mut hold = kill;
    let gateway = Gateway::observed(
        vec![reply(format, "FIRST"), reply(format, "SECOND")],
        move |bytes| {
            sent.send(bytes.to_vec()).unwrap();
            if std::mem::take(&mut hold) {
                killed.recv_timeout(Duration::from_secs(15)).unwrap();
                return false;
            }
            true
        },
    );
    let command = |prompt: &str| {
        let mut cmd = binary();
        cmd.current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", format.name())
            .args(["run", "--model", "fixture", "--session", "same"]);
        if !defaults {
            cmd.args(["--engines", "none"]);
        }
        cmd.arg(prompt);
        cmd
    };
    let send = |prompt, answer| {
        let output = command(prompt).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), answer);
    };
    let receive = || bodies.recv_timeout(Duration::from_secs(15)).unwrap();
    if kill {
        let mut child = command("initial-marker").spawn().unwrap();
        let interrupted = receive();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        if change {
            std::fs::write(work.join("AGENTS.md"), "after-kill-guide").unwrap();
        }
        release.send(()).unwrap();
        send("next-marker", "SECOND");
        assert_eq!(receive(), interrupted);
    } else {
        send("initial-marker", "FIRST");
        receive();
        send("next-marker", "SECOND");
    }
    let body = String::from_utf8(receive()).unwrap();
    if change {
        assert_eq!(body.matches("after-kill-guide").count(), 1);
    }
    for text in ["initial-marker", "FIRST", "next-marker"] {
        assert_eq!(body.matches(text).count(), 1, "{body}");
    }
    assert_eq!(gateway.requests().len(), if kill { 3 } else { 2 });
}

macro_rules! cases {
    ($format:ident, $defaults:literal, $finished:ident, $killed:ident) => {
        #[test]
        fn $finished() {
            reopen(Format::$format, $defaults, false);
        }
        #[test]
        fn $killed() {
            reopen(Format::$format, $defaults, true);
        }
    };
}

cases!(Messages, false, messages_none, messages_none_killed);
cases!(Messages, true, messages_default, messages_default_killed);
cases!(Responses, false, responses_none, responses_none_killed);
cases!(Responses, true, responses_default, responses_default_killed);

#[test]
fn folder_change_during_follow_up_is_recorded_before_next_idle_prompt() {
    use psyche_record::Sessions;
    use psyche_types::{Entry, Owner, SessionKey};
    use serde_json::Value;
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let guide = work.join("AGENTS.md");
    std::fs::write(&guide, "original-guide").unwrap();
    let (release, held) = mpsc::channel();
    let (started, pending) = mpsc::channel();
    let mut first = true;
    let limit = Duration::from_secs(10);
    let gateway = Gateway::observed(vec![reply(Format::Responses, "DONE"); 3], move |_| {
        if std::mem::take(&mut first) {
            started.send(()).unwrap();
            return held.recv_timeout(limit).is_ok();
        }
        true
    });
    let mut child = binary()
        .current_dir(&work)
        .env("PSYCHE_HOME", root.path())
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .env("PSYCHE_FORMAT", Format::Responses.name())
        .env("PSYCHE_ENGINES", "none")
        .args(["rpc", "--model", "fixture", "--session", "same"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    let until = |kind: &str| loop {
        let event = rx.recv_timeout(limit).unwrap();
        if event["type"] == kind {
            break event;
        }
        assert_ne!(event["type"], "error", "{event}");
    };
    until("ready");
    writeln!(input, "{}", json!({"type":"prompt","id":1,"text":"start"})).unwrap();
    let run = until("accepted")["run"].clone();
    pending.recv_timeout(limit).unwrap();
    std::fs::write(&guide, "revised-guide").unwrap();
    writeln!(input, "{}", json!({"type":"prompt","id":2,"text":"busy"})).unwrap();
    assert_eq!(until("error")["id"], 2);
    let words = json!({"type":"words","id":3,"run":run,"when":"follow","text":"extra"});
    writeln!(input, "{words}").unwrap();
    assert_eq!(until("accepted")["id"], 3);
    release.send(()).unwrap();
    until("done");
    writeln!(input, "{}", json!({"type":"prompt","id":4,"text":"next"})).unwrap();
    until("done");
    drop(input);
    assert!(child.wait().unwrap().success());
    let requests = gateway.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].to_string().contains("extra"));
    assert!(!requests[1].to_string().contains("revised-guide"));
    assert_eq!(requests[2].to_string().matches("revised-guide").count(), 1);
    let entries = Sessions::at(root.path().join("sessions"))
        .entries(&SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "same".into(),
        })
        .unwrap();
    let mut changes = entries.items.iter().filter_map(|item| match &item.event {
        Entry::Note(_, note) if note.text.contains("revised-guide") => Some(item.seq),
        _ => None,
    });
    let change = changes.next().unwrap();
    assert!(changes.next().is_none());
    let last = entries
        .items
        .iter()
        .rfind(|item| matches!(item.event, Entry::Words(_)))
        .unwrap();
    assert!(change < last.seq);
}

#[test]
fn repeated_pieria_additions_resume_but_changed_additions_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let gateway = Gateway::new(vec![
        reply(Format::Responses, "FIRST"),
        reply(Format::Responses, "SECOND"),
    ]);
    let run = |addition: &str| {
        binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .args(["run", "--model", "fixture", "--session", "same"])
            .args(["--append-instructions", addition, "Hello"])
            .output()
            .unwrap()
    };
    assert!(run("Be brief.").status.success());
    let changed = run("Be brief");
    assert_eq!(changed.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&changed.stderr).contains("instructions"));
    assert_eq!(gateway.requests().len(), 1);
    assert!(run("Be brief.").status.success());
    assert_eq!(gateway.requests().len(), 2);
}
