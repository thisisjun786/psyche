// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::support::{self, Gateway};
use psyche_record::Sessions;
use psyche_types::{Entry, Format, How, Owner, SessionKey};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

const FORMATS: [Format; 2] = [Format::Messages, Format::Responses];
const KEY: &str = "q7Bm4N2z";

fn binary() -> Command {
    if let Some(path) = std::env::var_os("PSYCHE_TEST_INSTALLED") {
        let mut cmd = Command::new(path);
        cmd.env_clear();
        cmd
    } else {
        support::binary()
    }
}

fn messages(block: Value, stop: &str) -> String {
    [
        json!({"type":"message_start","message":{}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect()
}

fn responses(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn call(format: Format, name: &str, args: Value) -> String {
    match format {
        Format::Messages => messages(
            json!({"type":"tool_use","id":name,"name":name,"input":args}),
            "tool_use",
        ),
        Format::Responses => responses(json!({
            "type":"function_call","call_id":name,"name":name,"arguments":args.to_string()
        })),
    }
}

fn answer(format: Format, text: &str) -> String {
    match format {
        Format::Messages => messages(json!({"type":"text","text":text}), "end_turn"),
        Format::Responses => responses(json!({
            "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
        })),
    }
}

fn catalog(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

fn delegate(
    root: &Path,
    format: Format,
    tool: &str,
    args: Value,
    inherit: bool,
    allow: &str,
) -> (How, String, usize) {
    let mut task = json!({"name":"helper","folder":"sub","task":"Handle the file"});
    if !inherit {
        task["tools"] = json!([tool]);
    }
    let gateway = Gateway::new(vec![
        call(format, "delegate", task),
        call(format, tool, args),
        answer(format, "child-verdict"),
        answer(format, "parent-finished"),
    ]);
    let work = root.join("work");
    let output = binary()
        .current_dir(&work)
        .env("PSYCHE_HOME", root)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", KEY)
        .env("PSYCHE_FORMAT", format.name())
        .args(["run", "--model", "fixture", "--session", "parent"])
        .args(["--allow", allow, "Delegate the file task"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{format:?} {output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("parent-finished"));
    let requests = gateway.requests();
    assert_eq!(requests.len(), 4, "{format:?}");
    assert!(requests.iter().all(|body| !body.to_string().contains(KEY)));
    let parent_tools = catalog(&requests[0]);
    let child_tools = catalog(&requests[1]);
    assert_eq!(catalog(&requests[2]), child_tools);
    for name in ["delegate", "correct", "remember"] {
        assert!(parent_tools.contains(&name));
        assert!(!child_tools.contains(&name));
    }
    if inherit {
        assert!(child_tools.contains(&tool));
    } else {
        assert_eq!(child_tools, [tool]);
    }
    assert_eq!(catalog(&requests[3]), parent_tools);
    assert_eq!(requests[3].to_string().matches("child-verdict").count(), 1);

    let db = Sessions::at(root.join("sessions"));
    let parent = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    };
    let entries = db.entries(&parent).unwrap();
    let mut starts = entries.items.iter().filter_map(|item| match &item.event {
        Entry::ChildStarted(start) => Some(start),
        _ => None,
    });
    let start = starts.next().unwrap();
    assert!(starts.next().is_none());
    assert_eq!(start.child.owner, parent.owner);
    assert_eq!(
        Path::new(&start.grant.folder),
        work.join("sub").canonicalize().unwrap()
    );
    assert_eq!(start.grant.tools.len(), child_tools.len());
    for name in &start.grant.tools {
        assert!(child_tools.contains(&name.as_str()));
    }
    let child = db.entries(&start.child).unwrap();
    assert!(
        matches!(&child.items[0].event, Entry::Opened(o) if o.parent.is_some() && o.grant == start.grant)
    );
    let mut results = child.items.iter().filter_map(|item| match &item.event {
        Entry::ToolResult { text, how, .. } => Some((*how, text)),
        _ => None,
    });
    let (how, text) = results.next().unwrap();
    assert!(results.next().is_none());
    assert!(!text.contains(KEY));
    let result = match format {
        Format::Messages => requests[2]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == tool)
            .unwrap()["content"]
            .as_str()
            .unwrap(),
        Format::Responses => requests[2]["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == tool)
            .unwrap()["output"]
            .as_str()
            .unwrap(),
    };
    assert!(!text.is_empty() && result.contains(text.as_str()));
    (how, result.to_owned(), child.launches.len())
}

#[test]
fn immediate_words_leave_the_child_running() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;
    const LIMIT: Duration = Duration::from_secs(10);
    for format in FORMATS {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        let (signal, held) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut first = true;
        let gateway = Gateway::routed(4, move |bytes| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            if std::mem::take(&mut first) {
                let args = json!({"name":"helper","task":"look","tools":["read"]});
                return Some(call(format, "delegate", args));
            }
            if catalog(&body) == ["read"] {
                signal.send(()).unwrap();
                wait.recv_timeout(LIMIT).unwrap();
                return Some(answer(format, "child-report"));
            }
            Some(answer(format, "parent-answer"))
        });
        let mut app = binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", KEY)
            .env("PSYCHE_FORMAT", format.name())
            .args(["chat", "--model", "fixture", "--session", "parent"])
            .args(["--engines", "none"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = app.stdin.take().unwrap();
        let output = BufReader::new(app.stdout.take().unwrap());
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let until = |prefix: &str| {
            while !lines.recv_timeout(LIMIT).unwrap().starts_with(prefix) {}
        };
        writeln!(input, "start").unwrap();
        until("Permission requested");
        writeln!(input, "/yes").unwrap();
        held.recv_timeout(LIMIT).unwrap();
        writeln!(input, "/interrupt check pears").unwrap();
        until("Accepted ");
        release.send(()).unwrap();
        drop(input);
        assert!(app.wait().unwrap().success());
        let requests = gateway.requests();
        assert_eq!(
            requests.iter().filter(|r| catalog(r) == ["read"]).count(),
            1
        );
        assert!(
            requests
                .iter()
                .any(|r| r.to_string().contains("check pears"))
        );
        let db = Sessions::at(root.path().join("sessions"));
        let entries = db
            .entries(&SessionKey {
                owner: Owner::new("psyche", "local", "core").unwrap(),
                name: "parent".into(),
            })
            .unwrap();
        let results: Vec<_> = entries
            .items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ChildSettled(end) => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].how, psyche_types::ChildHow::Done);
        assert!(results[0].result.contains("child-report"));
    }
}

#[test]
fn read_only_child_cannot_write_or_delegate_even_with_allow_all() {
    for format in FORMATS {
        for (name, args) in [
            ("write", json!({"path":"note","content":"unexpected"})),
            ("delegate", json!({"name":"second","task":"go","tools":[]})),
        ] {
            let root = tempfile::tempdir().unwrap();
            let work = root.path().join("work");
            fs::create_dir_all(work.join("sub")).unwrap();
            let gateway = Gateway::new(vec![
                call(
                    format,
                    "delegate",
                    json!({"name":"helper","task":"read","folder":"sub","tools":["read"]}),
                ),
                call(format, name, args),
                answer(format, "child-end"),
                answer(format, "parent-end"),
            ]);
            let output = binary()
                .current_dir(&work)
                .env("PSYCHE_HOME", root.path())
                .env("ICARUS_BASE_URL", gateway.base_url())
                .env("ICARUS_API_KEY", KEY)
                .env("PSYCHE_FORMAT", format.name())
                .args(["run", "--model", "fixture", "--session", "parent"])
                .args(["--engines", "none", "--allow", "all", "go"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(catalog(&gateway.requests()[1]), ["read"]);
            assert!(!work.join("sub/note").try_exists().unwrap());
            let db = Sessions::at(root.path().join("sessions"));
            let rows = db
                .list(&Owner::new("psyche", "local", "core").unwrap())
                .unwrap();
            assert_eq!(rows.len(), 2);
            let child = rows.iter().find(|r| r.key.name != "parent").unwrap();
            let entries = db.entries(&child.key).unwrap();
            assert!(entries.launches.is_empty());
            assert!(
                !entries
                    .items
                    .iter()
                    .any(|i| matches!(i.event, Entry::ChildStarted(_)))
            );
            assert!(entries.items.iter().any(|i| matches!(
                &i.event,
                Entry::ToolResult {
                    how: How::Blocked,
                    ..
                }
            )));
        }
    }
}

#[test]
fn child_reads_masked_file_with_explicit_or_inherited_tools() {
    for format in FORMATS {
        for inherit in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let sub = root.path().join("work/sub");
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join("note"), format!("orchard {KEY} visitor")).unwrap();
            let (how, text, launches) = delegate(
                root.path(),
                format,
                "read",
                json!({"path":"note"}),
                inherit,
                "delegate",
            );
            assert_eq!(how, How::Done);
            assert_eq!(launches, 1);
            assert!(text.contains("orchard «redacted-secret» visitor"), "{text}");
        }
    }
}

#[test]
fn child_cannot_read_parent_file_directly_or_through_symlink() {
    for format in FORMATS {
        for path in ["../outside", "link"] {
            let root = tempfile::tempdir().unwrap();
            let work = root.path().join("work");
            fs::create_dir_all(work.join("sub")).unwrap();
            fs::write(work.join("outside"), "parent-only-marker").unwrap();
            symlink("../outside", work.join("sub/link")).unwrap();
            let (how, text, _) = delegate(
                root.path(),
                format,
                "read",
                json!({"path":path}),
                false,
                "delegate",
            );
            assert_eq!(how, How::Failed, "{path}: {text}");
            assert!(!text.contains("parent-only-marker"));
        }
    }
}

#[test]
fn child_write_requires_its_own_allowance_and_launches_once() {
    for format in FORMATS {
        for (allow, permitted) in [("delegate", false), ("delegate,write", true)] {
            let root = tempfile::tempdir().unwrap();
            let work = root.path().join("work");
            fs::create_dir_all(work.join("sub")).unwrap();
            let (how, text, launches) = delegate(
                root.path(),
                format,
                "write",
                json!({"path":"note","content":"written by child"}),
                false,
                allow,
            );
            assert_eq!(launches, usize::from(permitted));
            assert!(!work.join("note").try_exists().unwrap());
            let note = work.join("sub/note");
            if permitted {
                assert_eq!(how, How::Done, "{text}");
                assert_eq!(fs::read_to_string(note).unwrap(), "written by child");
            } else {
                assert_eq!(how, How::Blocked, "{text}");
                assert!(text.contains("parent must perform this action"), "{text}");
                assert!(!note.try_exists().unwrap());
            }
        }
    }
}

#[test]
fn worker_receives_just_its_kit_and_authorized_tools() {
    for engine in ["pieria", "none"] {
        let root = tempfile::tempdir().unwrap();
        let product = root.path().join("product");
        fs::create_dir_all(product.join("agents")).unwrap();
        fs::write(
            product.join("product.yaml"),
            format!(
                "format: unstable-1\nname: Desk\nmade_for: {}\n",
                env!("CARGO_PKG_VERSION")
            ),
        )
        .unwrap();
        fs::write(product.join("agents/desk.yaml"), "name: Dana\ncapabilities: [research, coding]\ngoal: {how: work-on, what: code, capability: coding, tools: [read, edit, shell]}\nworker: {kind: archive, capability: research, tools: [read], instructions: Consult the original log.}\n").unwrap();
        let format = Format::Responses;
        let gateway = Gateway::new(vec![
            call(
                format,
                "delegate",
                json!({"name":"reader","task":"Check the log."}),
            ),
            call(format, "read", json!({"path":"log.txt"})),
            answer(format, "worker done"),
            answer(format, "parent done"),
        ]);
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("log.txt"), "archived").unwrap();
        let output = binary()
            .current_dir(&work)
            .env("PSYCHE_PRODUCT", product)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", KEY)
            .env("PSYCHE_FORMAT", format.name())
            .args([
                "run",
                "--engines",
                engine,
                "--model",
                "fixture",
                "--allow",
                "delegate",
                "parent-only words",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let requests = gateway.requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(
            engine == "pieria",
            requests[0]["instructions"]
                .as_str()
                .unwrap()
                .contains("# Target: code")
        );
        for child in &requests[1..3] {
            assert_eq!(catalog(child), ["read"]);
            let fixed = child["instructions"].as_str().unwrap();
            assert_eq!(
                fixed.matches("Consult the original log.").count(),
                usize::from(engine == "pieria")
            );
            assert_eq!(
                fixed.starts_with("- Distinguish verified facts"),
                engine == "pieria"
            );
            assert!(
                !child.to_string().contains("parent-only words")
                    && !fixed.contains("# Target: code")
            );
            assert_eq!(child["prompt_cache_key"], requests[1]["prompt_cache_key"]);
        }
        assert!(requests[2]["input"].to_string().contains("archived"));
    }
}
