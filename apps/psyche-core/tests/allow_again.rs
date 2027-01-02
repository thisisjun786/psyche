// SPDX-License-Identifier: AGPL-3.0-only
#[path = "stop_work/rpc.rs"]
mod rpc;
mod support;

use psys_session_journal::{Entries, Sessions};
use psys_types::{Entry, Format, How, Owner, SessionKey, events::Event};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use support::Gateway;

fn reply<'a>(format: Format, calls: impl IntoIterator<Item = (&'a str, &'a str, Value)>) -> String {
    let events = match format {
        Format::Messages => {
            let mut blocks: Vec<_> = calls
                .into_iter()
                .map(|(id, name, args)| json!({"type":"tool_use","id":id,"name":name,"input":args}))
                .collect();
            let stop = if blocks.is_empty() {
                blocks.push(json!({"type":"text","text":"finished"}));
                "end_turn"
            } else {
                "tool_use"
            };
            let mut events = vec![json!({"type":"message_start","message":{}})];
            for (index, block) in blocks.into_iter().enumerate() {
                events.push(
                    json!({"type":"content_block_start","index":index,"content_block":block}),
                );
                events.push(json!({"type":"content_block_stop","index":index}));
            }
            events.push(json!({"type":"message_delta","delta":{"stop_reason":stop}}));
            events.push(json!({"type":"message_stop"}));
            events
        }
        Format::Responses => {
            let mut output = vec![];
            for (id, name, args) in calls {
                output.push(json!({
                    "type":"function_call","call_id":id,"name":name,"arguments":args.to_string()
                }));
            }
            if output.is_empty() {
                output.push(json!({"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"finished"}]}));
            }
            vec![json!({"type":"response.completed","response":{"output":output}})]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn shell(format: Format) -> String {
    let args = json!({"command":"echo started >> launches; echo receipt"});
    reply(format, Some(("shell-call", "shell", args)))
}

struct Journal {
    key: SessionKey,
    path: PathBuf,
    bytes: String,
}

impl Journal {
    fn capture(root: &Path, key: SessionKey) -> Self {
        let file = format!(
            "s{}.jsonl",
            base16ct::lower::encode_string(key.name.as_bytes())
        );
        let path = fs::read_dir(root.join("sessions"))
            .unwrap()
            .map(|dir| dir.unwrap().path().join(&file))
            .find(|path| path.is_file())
            .unwrap();
        let bytes = fs::read_to_string(&path).unwrap();
        assert!(bytes.ends_with('\n'));
        Self { key, path, bytes }
    }

    // Only complete physical lines are durable. A line can commit several
    // entries, including records absent from the public item stream.
    fn prefixes(&self) -> impl Iterator<Item = &str> {
        self.bytes
            .match_indices('\n')
            .map(|(i, _)| &self.bytes[..=i])
    }
}

struct Scene {
    root: tempfile::TempDir,
    format: Format,
    db: Sessions,
    parent: Journal,
    marker: PathBuf,
    gateway: Gateway,
}

fn command(root: &Path, format: Format, gateway: &Gateway, mode: &str) -> Command {
    let mut cmd = std::env::var_os("PSYCHE_TEST_INSTALLED")
        .map(Command::new)
        .unwrap_or_else(support::binary);
    cmd.env_clear()
        .env("PSYCHE_SEAT_STORAGE", "file")
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_APPROVALS", "every")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .env("PSYCHE_FORMAT", format.name())
        .env("PSYCHE_ENGINES", "none")
        .args([mode, "--session", "parent", "--model", "fixture"]);
    cmd
}

fn run(root: &Path, format: Format, gateway: &Gateway, allow: &str, prompt: &str) -> Output {
    let mut cmd = command(root, format, gateway, "run");
    if !allow.is_empty() {
        cmd.args(["--allow", allow]);
    }
    cmd.arg(prompt).output().unwrap()
}

#[test]
fn an_approved_parent_shell_cannot_write_outside_its_grant_without_plugs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("work")).unwrap();
    let format = Format::Messages;
    let args = json!({"command":"printf inside > marker && printf outside > ../outside"});
    let gateway = Gateway::new(vec![
        reply(format, Some(("shell-call", "shell", args))),
        reply(format, None),
    ]);
    let output = run(root, format, &gateway, "shell", "check");
    assert!(!root.join("outside").try_exists().unwrap(), "{output:?}");
    let journal = Sessions::at(root.join("sessions"))
        .entries(&parent_key())
        .unwrap();
    check_result(&journal, "shell-call", How::Failed);
    if !root.join("work/marker").exists() {
        assert!(journal.items.iter().any(|item| matches!(
            &item.event, Entry::ToolResult { text, .. } if text.contains("shell confinement")
        )));
    }
}

#[test]
fn an_unanswered_chat_question_is_not_an_approval() {
    use std::io::Write;
    use std::process::Stdio;
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let gateway = Gateway::new(vec![
            shell(format),
            reply(format, None),
            reply(format, None),
        ]);
        let mut chat = command(root.path(), format, &gateway, "chat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(chat.stdin.take().unwrap(), "initial").unwrap();
        let output = chat.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("Permission requested"));
        let output = run(root.path(), format, &gateway, "all", "continue");
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Refused tool: shell"));
        assert!(!root.path().join("work/launches").exists());
    }
}

#[test]
fn stopping_with_an_unanswered_sibling_never_repeats_the_approved_shell() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir(root.join("work")).unwrap();
        let marker = root.join("work/launches");
        let calls = ["pending", "approved"].map(|id| {
            let args = json!({"command":format!("echo {id} >> launches")});
            (id, "shell", args)
        });
        let seed = Gateway::new(vec![reply(format, calls)]);
        let mut rpc = rpc::Rpc::open(root, &seed, format);
        let turn = rpc.prompt("initial");
        let first = rpc.until("permission");
        let second = rpc.until("permission");
        assert_eq!(first["call"], "pending");
        assert_eq!(second["call"], "approved");
        rpc.send(json!({
            "type":"decision","id":2,"run":turn,"act":second["act"],
            "revision":second["revision"],"permission":second["permission"],"allow":true
        }));
        assert_eq!(rpc.until("decision")["taken"], true);
        assert_eq!(rpc.until("tool_ended")["call"], "approved");
        assert_eq!(fs::read_to_string(&marker).unwrap(), "approved\n");
        rpc.send(json!({"type":"stop","id":3,"run":turn}));
        assert_eq!(
            rpc.until("permission_closed")["permission"],
            first["permission"]
        );
        assert_eq!(rpc.until("stopped")["run"], turn);
        rpc.finish(130);

        let db = Sessions::at(root.join("sessions"));
        let journal = Journal::capture(root, parent_key());
        // Restore the first complete batch containing each event, before
        // either the launch or the stop cleanup can be mistaken for durable.
        let restore = |event: fn(&Entry) -> bool| {
            for prefix in journal.prefixes() {
                fs::write(&journal.path, prefix).unwrap();
                let entries = db.entries(&journal.key).unwrap();
                if entries.items.iter().any(|i| event(&i.event)) {
                    return entries;
                }
            }
            panic!("missing journal boundary for {format:?}");
        };
        let reopen = |code, replies| {
            let gateway = Gateway::new(vec![rpc::reply(format, None); replies]);
            let output = run(root, format, &gateway, "all", "continue");
            assert_eq!(output.status.code(), Some(code), "{format:?}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("fresh-answer"));
            assert_eq!(fs::read_to_string(&marker).unwrap(), "approved\n");
            let entries = db.entries(&journal.key).unwrap();
            assert_eq!(entries.launches.len(), 1);
            assert_eq!(entries.launches[0].receipt.act, second["act"]);
            check_result(&entries, "pending", How::Blocked);
            check_result(&entries, "approved", How::Done);
            entries
        };
        let stopped = restore(|e| matches!(e, Entry::Loop(Event::Stop)));
        let resumed = reopen(0, 1);
        assert_eq!(resumed.launches, stopped.launches);
        assert!(
            resumed
                .items
                .iter()
                .any(|i| matches!(&i.event, Entry::Ended { why, .. } if why == "Stopped"))
        );

        let approved = restore(|e| matches!(e, Entry::QuestionClosed { yes: true, .. }));
        assert!(approved.launches.is_empty());
        fs::remove_file(&marker).unwrap();
        // The answer and the check for the changed file take two replies. A
        // refusal arriving during model generation can require a third.
        reopen(6, 3);
    }
}

fn parent_key() -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    }
}

fn check_result(journal: &Entries, call: &str, expected: How) {
    let results: Vec<_> = journal
        .items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } if id == call => {
                Some(*how)
            }
            _ => None,
        })
        .collect();
    assert_eq!(results, [expected], "{call}");
}

impl Scene {
    fn new(format: Format, delegated: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir_all(work.join("nested")).unwrap();
        let marker = work.join(if delegated {
            "nested/launches"
        } else {
            "launches"
        });
        // The command changes a file, so its run is asked once for a check.
        let mut script = vec![shell(format), reply(format, None), reply(format, None)];
        let allow = if delegated {
            script.insert(0, delegate(format));
            script.push(reply(format, None));
            "delegate,shell"
        } else {
            "shell"
        };
        let requests = script.len();
        let seed = Gateway::new(script);
        let output = run(root.path(), format, &seed, allow, "initial");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(seed.requests().len(), requests);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "started\n");
        let db = Sessions::at(root.path().join("sessions"));
        let parent = Journal::capture(root.path(), parent_key());
        // A resumed parent and child may ask for the next reply in either order.
        let gateway = Gateway::routed(256, move |bytes| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            let child = matches!(body["tools"].as_array().map(Vec::as_slice),
                Some([tool]) if tool["name"] == "shell");
            let history = body.to_string();
            Some(if delegated && !child {
                // Wait until the new prompt has been delivered before
                // proposing a fresh delegation. An older delegate question
                // belongs to the original invocation.
                if history.contains("delegate-call") || !history.contains("continue") {
                    reply(format, None)
                } else {
                    delegate(format)
                }
            } else if history.contains("shell-call") {
                reply(format, None)
            } else {
                shell(format)
            })
        });
        Self {
            root,
            format,
            db,
            parent,
            marker,
            gateway,
        }
    }

    fn reopen(&self, allow: &str, launched: bool) -> Output {
        // Preserve the seed's external effect only once release was possible.
        fs::write(&self.marker, if launched { "started\n" } else { "" }).unwrap();
        let before = self.gateway.requests().len();
        let output = run(
            self.root.path(),
            self.format,
            &self.gateway,
            allow,
            "continue",
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("finished"),
            "{output:?}, requests during reopen: {:?}",
            &self.gateway.requests()[before..]
        );
        output
    }

    fn check_shell(&self, key: &SessionKey, expected: How) {
        let journal = self.db.entries(key).unwrap();
        let starts = usize::from(expected != How::Blocked);
        assert_eq!(
            fs::read_to_string(&self.marker).unwrap(),
            "started\n".repeat(starts)
        );
        assert_eq!(journal.launches.len(), starts);
        check_result(&journal, "shell-call", expected);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Fresh,
    Proposed,
    Granted,
    Launched,
    Finished,
}

fn phase(journal: &Entries) -> Phase {
    if !journal.launches.is_empty() {
        return if journal
            .items
            .iter()
            .any(|i| matches!(i.event, Entry::ToolResult { .. } | Entry::LateTool { .. }))
        {
            Phase::Finished
        } else {
            Phase::Launched
        };
    }
    let mut phase = Phase::Fresh;
    for item in &journal.items {
        match &item.event {
            Entry::Loop(Event::Called { .. }) => phase = Phase::Proposed,
            Entry::QuestionClosed { yes: true, .. } | Entry::Loop(Event::Allowed { .. }) => {
                phase = Phase::Granted
            }
            _ => {}
        }
    }
    phase
}

fn expected(phase: Phase) -> How {
    match phase {
        Phase::Proposed => How::Blocked,
        Phase::Launched => How::Unknown,
        _ => How::Done,
    }
}

fn parent(format: Format) {
    let scene = Scene::new(format, false);
    let journal = &scene.parent;
    let mut seen = Vec::new();
    for (n, prefix) in journal.prefixes().enumerate() {
        fs::write(&journal.path, prefix).unwrap();
        let state = phase(&scene.db.entries(&journal.key).unwrap());
        seen.push(state);
        let launched = matches!(state, Phase::Launched | Phase::Finished);
        let check = |allow, outcome, code| {
            eprintln!("{format:?} parent batch {} {state:?} allow={allow}", n + 1);
            fs::write(&journal.path, prefix).unwrap();
            let output = scene.reopen(allow, launched);
            assert_eq!(output.status.code(), Some(code), "{output:?}");
            scene.check_shell(&journal.key, outcome);
        };
        let code = match state {
            Phase::Proposed => 6,
            Phase::Launched => 7,
            _ => 0,
        };
        check("shell", expected(state), code);
        if state == Phase::Launched {
            check("all", How::Unknown, 7);
        }
    }
    seen.dedup();
    use Phase::*;
    assert_eq!(seen, [Fresh, Proposed, Granted, Launched, Finished]);
    for prefix in journal.prefixes() {
        fs::write(&journal.path, prefix).unwrap();
        if phase(&scene.db.entries(&journal.key).unwrap()) != Granted {
            continue;
        }
        let denied = scene.reopen("", false);
        assert_eq!(denied.status.code(), Some(6), "{denied:?}");
        scene.check_shell(&journal.key, How::Blocked);
        for mode in ["chat", "rpc"] {
            fs::write(&journal.path, prefix).unwrap();
            let output = command(scene.root.path(), format, &scene.gateway, mode)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(5), "{mode}: {output:?}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            if mode == "chat" {
                assert!(stdout.contains("Permission requested"), "{stdout}");
            } else {
                assert!(
                    stdout.lines().any(|line| {
                        let event: Value = serde_json::from_str(line).unwrap();
                        event["type"] == "permission" && event["tool"] == "shell"
                    }),
                    "{stdout}"
                );
            }
            assert!(scene.db.entries(&journal.key).unwrap().launches.is_empty());
            assert!(fs::read(&scene.marker).unwrap().is_empty());
        }
    }
}

#[test]
fn messages_parent_prefixes() {
    parent(Format::Messages);
}

#[test]
fn responses_parent_prefixes() {
    parent(Format::Responses);
}

fn delegate(format: Format) -> String {
    let args = json!({
        "name":"runner","task":"Run the command","folder":"nested","tools":["shell"]
    });
    reply(format, Some(("delegate-call", "delegate", args)))
}

fn child_key(journal: &Entries) -> Option<SessionKey> {
    let mut keys = journal.items.iter().filter_map(|item| match &item.event {
        Entry::ChildStarted(start) => Some(start.child.clone()),
        _ => None,
    });
    let key = keys.next();
    assert!(keys.next().is_none(), "duplicate child start");
    key
}

fn settlements(journal: &Entries) -> usize {
    journal
        .items
        .iter()
        .filter(|i| matches!(i.event, Entry::ChildSettled(_)))
        .count()
}

fn child(format: Format) {
    let scene = Scene::new(format, true);
    let parent = &scene.parent;
    let entries = || scene.db.entries(&parent.key).unwrap();
    let child = Journal::capture(scene.root.path(), child_key(&entries()).unwrap());
    let check = |prefix: &str, saved: Option<&str>, state: Phase, allow, outcome| {
        fs::write(&parent.path, prefix).unwrap();
        if let Some(saved) = saved {
            fs::write(&child.path, saved).unwrap();
        } else if child.path.exists() {
            fs::remove_file(&child.path).unwrap();
        }
        let started = child_key(&entries());
        let launched = matches!(state, Phase::Launched | Phase::Finished);
        let output = scene.reopen(allow, launched);
        assert!(output.status.success(), "{output:?}");
        let parent = entries();
        let actual = child_key(&parent).unwrap();
        if let Some(started) = started {
            assert_eq!(actual, started);
        }
        assert_eq!(settlements(&parent), 1);
        scene.check_shell(&actual, outcome);
        if actual != child.key {
            fs::remove_file(Journal::capture(scene.root.path(), actual).path).unwrap();
        }
    };

    // Before ChildStarted there is no child journal. After ChildSettled
    // the entire child journal is durable. In between, exercise every
    // child batch with the parent still waiting for that exact child.
    let mut pending = None;
    for (n, prefix) in parent.prefixes().enumerate() {
        fs::write(&parent.path, prefix).unwrap();
        let before = entries();
        eprintln!("{format:?} delegation batch {}", n + 1);
        if phase(&before) == Phase::Proposed {
            if child.path.exists() {
                fs::remove_file(&child.path).unwrap();
            }
            let output = scene.reopen("delegate,shell", false);
            assert_eq!(output.status.code(), Some(6), "{output:?}");
            assert!(child_key(&entries()).is_none());
            assert!(!child.path.exists());
            assert_eq!(fs::read(&scene.marker).unwrap(), b"");
            fs::write(&child.path, &child.bytes).unwrap();
        } else if settlements(&before) == 1 {
            check(
                prefix,
                Some(&child.bytes),
                Phase::Finished,
                "delegate,shell",
                How::Done,
            );
        } else {
            if child_key(&before).is_some() {
                pending = Some(prefix);
            }
            check(prefix, None, Phase::Fresh, "delegate,shell", How::Done);
        }
    }
    let pending = pending.expect("parent never waited for child");
    let mut seen = Vec::new();
    for (n, prefix) in child.prefixes().enumerate() {
        fs::write(&child.path, prefix).unwrap();
        let state = phase(&scene.db.entries(&child.key).unwrap());
        eprintln!("{format:?} child batch {} {state:?}", n + 1);
        seen.push(state);
        let resume = |allow, outcome| check(pending, Some(prefix), state, allow, outcome);
        resume("delegate,shell", expected(state));
        if state == Phase::Granted {
            resume("delegate", How::Blocked);
        }
        if state == Phase::Launched {
            resume("all", How::Unknown);
        }
    }
    seen.dedup();
    use Phase::*;
    assert_eq!(seen, [Fresh, Proposed, Granted, Launched, Finished]);
}

// The child worker always runs --confined. restrict_shell requires native x86-64 Linux.
#[test]
#[cfg_attr(
    not(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )),
    ignore = "requires shell confinement"
)]
fn messages_child_prefixes() {
    child(Format::Messages);
}

#[test]
#[cfg_attr(
    not(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )),
    ignore = "requires shell confinement"
)]
fn responses_child_prefixes() {
    child(Format::Responses);
}
