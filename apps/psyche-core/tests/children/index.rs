// SPDX-License-Identifier: AGPL-3.0-only
use crate::support;
use psys_types::Format;
use serde_json::{Value, json};
use std::{process::Command, sync::mpsc, time::Duration};

fn response(format: Format, text: Option<&str>, tokens: u64) -> String {
    let args = json!({"name":"reader","task":"check this","tools":[]});
    let events = match format {
        Format::Responses => {
            let block = match text {
                Some(t) => {
                    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":t}]})
                }
                None => {
                    json!({"type":"function_call","id":"fc","call_id":"call","name":"delegate","arguments":args.to_string()})
                }
            };
            vec![
                json!({"type":"response.completed","response":{"output":[block],"usage":{"input_tokens":tokens,"output_tokens":tokens,"input_tokens_details":{"cached_tokens":0}}}}),
            ]
        }
        Format::Messages => {
            let (block, delta, stop) = match text {
                Some(t) => (
                    json!({"type":"text","text":""}),
                    json!({"type":"text_delta","text":t}),
                    "end_turn",
                ),
                None => (
                    json!({"type":"tool_use","name":"delegate","id":"call","input":{}}),
                    json!({"type":"input_json_delta","partial_json":args.to_string()}),
                    "tool_use",
                ),
            };
            vec![
                json!({"type":"message_start","message":{"usage":{"input_tokens":tokens}}}),
                json!({"type":"content_block_start","index":0,"content_block":block}),
                json!({"type":"content_block_delta","index":0,"delta":delta}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":tokens}}),
                json!({"type":"message_stop"}),
            ]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

struct Scene {
    root: tempfile::TempDir,
    gateway: support::Gateway,
    format: Format,
    child: String,
}

impl Scene {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = if let Some(bin) = std::env::var_os("PSYCHE_TEST_INSTALLED") {
            Command::new(bin)
        } else {
            support::binary()
        };
        cmd.env_clear()
            .env("PSYCHE_SEAT_STORAGE", "file")
            .current_dir(self.root.path().join("work"))
            .env("PSYCHE_HOME", self.root.path())
            .env("ICARUS_BASE_URL", self.gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", self.format.name())
            .env("PSYCHE_MODEL", "fixture")
            .env("PSYCHE_ENGINES", "none")
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn new(format: Format, kill: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        let (signal, held) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut count = 0;
        let gateway = support::Gateway::observed(
            vec![
                response(format, None, 10),
                response(format, Some("reviewed"), 21),
                response(format, Some("complete"), 30),
            ],
            move |_| {
                count += 1;
                if kill && count == 2 {
                    signal.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    return false;
                }
                true
            },
        );
        let mut scene = Self {
            root,
            gateway,
            format,
            child: String::new(),
        };
        let args = ["run", "--session", "parent", "--allow", "all", "go"];
        if kill {
            let mut child = scene.cmd(&args).spawn().unwrap();
            held.recv_timeout(Duration::from_secs(10)).unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            release.send(()).unwrap();
        } else {
            assert!(scene.run(&args).contains("complete"));
        }
        let db = psys_session_journal::Sessions::at(scene.root.path().join("sessions"));
        let owner = psys_types::Owner::new("psyche", "local", "core").unwrap();
        let rows = db.list(&owner).unwrap();
        assert_eq!(rows.len(), 2);
        scene.child = rows
            .into_iter()
            .find(|r| r.key.name != "parent")
            .unwrap()
            .key
            .name;
        scene
    }
}

#[test]
fn child_is_not_a_conversation() {
    let scene = Scene::new(Format::Responses, false);
    let list = scene.run(&["sessions"]);
    assert!(
        list.contains("parent") && !list.contains(&scene.child),
        "{list}"
    );
}

#[test]
fn direct_child_access_is_refused() {
    let scene = Scene::new(Format::Responses, false);
    let name = scene.child.as_str();
    let mut codes = Vec::new();
    for args in [
        &["resume", name][..],
        &["run", "--session", name, "go"],
        &["fork", name, "copy"],
    ] {
        codes.push(scene.cmd(args).output().unwrap().status.code());
    }
    assert_eq!(codes, [Some(4); 3]);
    assert_eq!(scene.gateway.requests().len(), 3);
}

#[test]
fn latest_resumes_parent_even_when_child_wrote_last() {
    for format in [Format::Messages, Format::Responses] {
        let scene = Scene::new(format, true);
        let output = scene.cmd(&["resume"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let requests = scene.gateway.requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[1], requests[2]);
        assert_eq!(requests[3].to_string().matches("reviewed").count(), 1);
        let db = psys_session_journal::Sessions::at(scene.root.path().join("sessions"));
        let key = psys_types::SessionKey {
            owner: psys_types::Owner::new("psyche", "local", "core").unwrap(),
            name: "parent".into(),
        };
        let events = db.entries(&key).unwrap().items;
        use psys_types::Entry;
        assert_eq!(
            events
                .iter()
                .filter(|i| matches!(i.event, Entry::ChildStarted(_)))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|i| matches!(i.event, Entry::ChildSettled(_)))
                .count(),
            1
        );
    }
}

#[test]
fn child_usage_is_separate_and_counted_once() {
    for format in [Format::Messages, Format::Responses] {
        let scene = Scene::new(format, false);
        for selector in [&[][..], &["--session", "parent"]] {
            let mut args = vec!["cache"];
            args.extend_from_slice(selector);
            let table = scene.run(&args);
            for (source, count) in [("conversation", 40), ("children", 21), ("total", 61)] {
                assert!(
                    table.lines().any(
                        |l| l.starts_with(source) && l.contains(&format!("\toutput={count}\t"))
                    ),
                    "{table}"
                );
            }
            args.push("--jsonl");
            let rows: Vec<Value> = scene
                .run(&args)
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows.iter()
                    .filter(|r| r["parent"] == "parent"
                        && r["session"] == scene.child
                        && r["output"] == 21)
                    .count(),
                1
            );
        }
    }
}

#[test]
fn a_run_streams_each_delegated_call_once_under_the_child() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        let scene = Scene {
            root,
            gateway: support::Gateway::new(vec![
                response(format, None, 10),
                response(format, Some("reviewed"), 21),
                response(format, Some("complete"), 30),
            ]),
            format,
            child: String::new(),
        };
        let out = scene.run(&[
            "run",
            "--session",
            "parent",
            "--allow",
            "all",
            "--jsonl",
            "go",
        ]);
        let rows: Vec<Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|row: &Value| row["type"] == "usage")
            .collect();
        let outputs: Vec<_> = rows.iter().map(|row| row["output"].as_u64()).collect();
        assert_eq!(outputs, [Some(10), Some(21), Some(30)], "{out}");
        for own in [&rows[0], &rows[2]] {
            assert!(own.get("session").is_none() && own.get("parent").is_none());
        }
        // The same call has the same position in the cache listing.
        let cached = scene.run(&["cache", "--session", "parent", "--jsonl"]);
        let child: Value = cached
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .find(|row: &Value| row["parent"] == "parent")
            .unwrap();
        for field in [
            "session", "parent", "seq", "run", "request", "attempt", "output",
        ] {
            assert_eq!(rows[1][field], child[field], "{field}");
        }
    }
}
