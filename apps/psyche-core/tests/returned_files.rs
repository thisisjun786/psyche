// SPDX-License-Identifier: AGPL-3.0-only
//! Files that reach the model through a tool: read from the work folder, or
//! attached again from an entry that a summary replaced.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use base64::{Engine, engine::general_purpose::STANDARD};
use psys_types::{Entry, Format, Item, Owner, SessionKey};
use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use support::Gateway;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR roses";
const PDF: &[u8] = b"%PDF-1.7 \x00\xff the lilac plan";
const MP3: &[u8] = b"ID3\x04\0\0\0\0\0\0\xff\xfb\x90\0 birdsong";
const FILM: &[u8] = b"\0\0\0\x20ftypisom\0\0\x02\0 waves";
/// Listens as well as it sees.
const MODEL: &str = "gpt-6.3-astra";

fn call(tool: &str, args: Value) -> String {
    rpc::reply(Format::Responses, Some(("call", tool, args)))
}

fn read(path: &str) -> String {
    call("read", json!({ "path": path }))
}

fn text(words: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":words}]
    }]}});
    format!("data: {event}\n\n")
}

struct Scene(tempfile::TempDir);

impl Scene {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        for (name, bytes) in [
            ("rose.png", PNG),
            ("plan.pdf", PDF),
            ("bird.mp3", MP3),
            ("waves.mp4", FILM),
        ] {
            fs::write(work.join(name), bytes).unwrap();
        }
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, gateway: &Gateway) -> Command {
        let mut command = support::binary();
        command
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .current_dir(self.path("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.path("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("PSYCHE_CODE_MODE", "on")
            .env("ICARUS_API_KEY", "fixture-only");
        command
    }

    fn rpc(&self, gateway: &Gateway, session: &str, model: &str) -> Rpc {
        let mut command = self.command(gateway);
        let rpc = Rpc::spawn(command.args(["rpc", "--session", session, "--model", model]));
        rpc.until("ready");
        rpc
    }

    /// One message in a process of its own, after a summary if `compact`.
    fn turn(&self, session: &str, model: &str, compact: bool, replies: &[String]) -> Vec<Value> {
        let gateway = Gateway::new(replies.to_vec());
        let mut rpc = self.rpc(&gateway, session, model);
        if compact {
            rpc.send(json!({"type":"compact","id":2}));
            rpc.until("compact_planned");
        }
        rpc.prompt("Go on.");
        loop {
            let event = rpc.next_event(Instant::now() + Duration::from_secs(15));
            match event["type"].as_str() {
                Some("done") => break,
                Some("error" | "failure") => panic!("{event}"),
                _ => {}
            }
        }
        rpc.finish(0);
        let sent = gateway.requests();
        assert_eq!(sent.len(), replies.len());
        sent
    }

    /// The person attaches the plan, and the entry that holds it.
    fn attach(&self) -> u64 {
        let gateway = Gateway::new(vec![text("Noted.")]);
        let args = ["run", "--session", "work", "--model", MODEL];
        let mut command = self.command(&gateway);
        let out = command
            .args(args)
            .args(["--file", "plan.pdf", "Keep it."])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let items = self.items("work");
        let holds = |item: &&Item| matches!(&item.event, Entry::Words(m) if !m.files.is_empty());
        items.iter().find(holds).unwrap().seq
    }

    fn forget(&self, session: &str, seq: u64) {
        let gateway = Gateway::new(vec![]);
        let mut rpc = self.rpc(&gateway, session, MODEL);
        rpc.send(json!({"type":"forget","id":9,"seq":seq}));
        rpc.until("forgotten");
        rpc.finish(0);
    }

    fn items(&self, session: &str) -> Vec<Item> {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: session.into(),
        };
        let sessions = psys_session_journal::Sessions::at(self.path("home/sessions"));
        sessions.entries(&key).unwrap().items
    }

    /// Everything that the sessions keep on disk, by path.
    fn kept(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(folder: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    found.push((path, bytes));
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.path("home/sessions"), &mut found);
        found
    }

    fn originals(&self) -> Vec<Vec<u8>> {
        let hash = |path: &Path| {
            path.parent()
                .is_some_and(|folder| folder.ends_with("files"))
                && !path.ends_with(".lock")
        };
        let kept = self.kept().into_iter().filter(|(path, _)| hash(path));
        kept.map(|(_, bytes)| bytes).collect()
    }
}

fn data(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

fn plan() -> Value {
    json!({"type":"input_file","filename":"plan.pdf","file_data":data("application/pdf", PDF)})
}

/// What the last tool call of a request answered.
fn result(request: &Value) -> &str {
    let input = request["input"].as_array().unwrap().iter().rev();
    let mut outputs = input.filter(|item| item["type"] == "function_call_output");
    outputs.next().unwrap()["output"].as_str().unwrap()
}

/// How often a request holds this part.
fn count(request: &Value, part: &Value) -> usize {
    request["input"]
        .to_string()
        .matches(&part.to_string())
        .count()
}

/// The input of `after` only adds to that of `before`.
fn extends(before: &Value, after: &Value) {
    let input = |request: &Value| request["input"].as_array().unwrap().clone();
    assert!(input(after).starts_with(&input(before)));
}

#[test]
fn a_picture_a_document_and_a_recording_reach_the_model_through_read() {
    let scene = Scene::new();
    let sent = scene.turn(
        "work",
        MODEL,
        false,
        &[
            read("rose.png"),
            read("plan.pdf"),
            read("bird.mp3"),
            text("Seen and heard."),
        ],
    );
    let parts = [
        json!({"type":"input_image","image_url":data("image/png", PNG)}),
        plan(),
        json!({"type":"input_audio","audio_url":data("audio/mpeg", MP3)}),
    ];
    for (at, part) in parts.iter().enumerate() {
        assert_eq!(count(&sent[at], part), 0);
        assert_eq!(count(&sent[at + 1], part), 1, "{}", sent[at + 1]["input"]);
        extends(&sent[at], &sent[at + 1]);
    }
    assert!(result(&sent[1]).contains(&format!("[rose.png · image · {} bytes", PNG.len())));
    // The person did not say any of it.
    let input = sent[1]["input"].to_string();
    assert!(input.contains("Output of read (call), not a message from the user"));
    assert_eq!(scene.originals().len(), 3);
    for (path, bytes) in scene.kept() {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(!text.contains(&STANDARD.encode(PDF)), "{path:?}");
    }

    // The folder can change. The conversation has its own copies.
    fs::remove_dir_all(scene.path("work")).unwrap();
    fs::create_dir(scene.path("work")).unwrap();
    let again = scene.turn("work", MODEL, false, &[text("Still here.")]);
    extends(&sent[3], &again[0]);
}

#[test]
fn a_model_that_cannot_take_a_file_gets_the_reason_and_goes_on() {
    let scene = Scene::new();
    fs::write(scene.path("work/tags.txt"), "ID3 tags name a song.\n").unwrap();
    let sent = scene.turn(
        "work",
        "fixture",
        false,
        &[
            read("rose.png"),
            call("read", json!({"path":"plan.pdf","about":"the plan"})),
            read("tags.txt"),
            text("I see."),
        ],
    );
    for (request, kind) in [(&sent[1], "image/png"), (&sent[2], "application/pdf")] {
        let why = format!("fixture cannot read {kind} on this connection. It was not attached.");
        assert!(result(request).contains(&why), "{}", result(request));
    }
    assert!(result(&sent[3]).contains("ID3 tags name a song."));
    let input = sent[3]["input"].to_string();
    assert!(!input.contains("base64") && !input.contains("input_image"));
    assert!(scene.originals().is_empty());

    let sent = scene.turn(
        "film",
        MODEL,
        false,
        &[read("waves.mp4"), text("No film then.")],
    );
    assert!(result(&sent[1]).contains("No model that Psyche connects to can read video yet."));
    assert!(scene.originals().is_empty());
}

#[test]
fn a_summarized_file_comes_back_once_and_goes_with_its_message() {
    let scene = Scene::new();
    let said = scene.attach();
    let look = || call("look_back", json!({ "seq": said }));
    // Nothing took it out of the request yet, so once is enough.
    let sent = scene.turn("work", MODEL, false, &[look(), text("Right there.")]);
    assert_eq!(count(&sent[1], &plan()), 1);
    assert!(result(&sent[1]).contains("[plan.pdf · PDF · still attached]"));

    let replies = [
        text("They sent a plan."),
        look(),
        look(),
        text("I have it again."),
    ];
    let sent = scene.turn("work", MODEL, true, &replies);
    assert_eq!(count(&sent[1], &plan()), 0);
    let listed = format!("plan.pdf · PDF · entry {said}");
    assert!(sent[1]["input"].to_string().contains(&listed));
    assert_eq!(count(&sent[2], &plan()), 1);
    assert!(result(&sent[2]).contains("[file: plan.pdf · PDF]"));
    extends(&sent[1], &sent[2]);
    // Another look finds the copy that the first one brought.
    assert_eq!(count(&sent[3], &plan()), 1);
    assert!(result(&sent[3]).contains("[plan.pdf · PDF · still attached]"));
    // It is the same original, and the result names where it came from.
    assert_eq!(scene.originals().len(), 1);
    let quoted = |item: &Item| {
        matches!(&item.event, Entry::ToolResult { from, files, .. }
            if !files.is_empty() && !from.is_empty())
    };
    assert!(scene.items("work").iter().any(quoted));

    let gateway = Gateway::new(vec![]);
    let mut fork = scene.command(&gateway);
    let forked = fork.args(["fork", "work", "copy"]).output().unwrap();
    assert!(forked.status.success(), "{forked:?}");
    let sha256 = scene
        .items("work")
        .iter()
        .find_map(|item| match &item.event {
            Entry::Words(m) => m.files.first().map(|file| file.sha256.clone()),
            _ => None,
        })
        .unwrap();
    scene.forget("work", said);
    assert!(scene.originals().is_empty());
    for (path, bytes) in scene.kept() {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(!text.contains(&sha256), "{path:?}");
    }
    for session in ["work", "copy"] {
        let sent = scene.turn(
            session,
            MODEL,
            false,
            &[
                text("The conversation continued."),
                look(),
                text("It is gone."),
            ],
        );
        let all = format!("{sent:?}");
        assert!(!all.contains("plan.pdf") && !all.contains("input_file"));
        assert!(sent[1].to_string().contains("The conversation continued."));
        assert!(result(&sent[2]).contains("No message or result to read"));
    }
}

#[test]
fn a_file_that_a_tool_read_comes_back_after_a_summary_too() {
    let scene = Scene::new();
    scene.turn("work", MODEL, false, &[read("plan.pdf"), text("Read.")]);
    let items = scene.items("work");
    let holds =
        |item: &&Item| matches!(&item.event, Entry::ToolResult { files, .. } if !files.is_empty());
    let output = items.iter().find(holds).unwrap().seq;
    let look = call("look_back", json!({ "seq": output }));
    let replies = [text("It read a plan."), look, text("Here it is.")];
    let sent = scene.turn("work", MODEL, true, &replies);
    assert_eq!(count(&sent[1], &plan()), 0);
    let listed = format!("plan.pdf · PDF · entry {output}");
    assert!(sent[1]["input"].to_string().contains(&listed));
    assert_eq!(count(&sent[2], &plan()), 1);
}

#[test]
fn a_file_too_large_for_a_request_or_the_context_stays_out() {
    let scene = Scene::new();
    let grow = |name: &str, start: &[u8], size: u64| {
        let path = scene.path("work").join(name);
        fs::write(&path, start).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_len(size).unwrap();
    };
    grow("first.png", PNG, 24 << 20);
    grow("second.png", PNG, 22 << 20);
    grow("huge.pdf", PDF, (45 << 20) + 1);
    // An estimated 80,000 tokens.
    grow("long.pdf", PDF, 2 << 20);
    let sent = scene.turn(
        "work",
        MODEL,
        false,
        &[
            read("huge.pdf"),
            read("first.png"),
            read("second.png"),
            text("One of them."),
        ],
    );
    assert!(result(&sent[1]).contains("larger than the 45 MiB that a request can carry"));
    assert!(result(&sent[2]).contains("[first.png · image · "));
    let full =
        "would come to 46 MiB, and a request to gpt-6.3-astra holds 45 MiB. It was not attached.";
    assert!(result(&sent[3]).contains(full), "{}", result(&sent[3]));
    let input = sent[3]["input"].as_array().unwrap();
    let pictures = |item: &Value| {
        let parts = item["content"].as_array().into_iter().flatten();
        parts.filter(|part| part["type"] == "input_image").count()
    };
    assert_eq!(input.iter().map(pictures).sum::<usize>(), 1);
    assert_eq!(scene.originals().len(), 1);

    // The file alone fits the first context, but not with an answer after it.
    for (window, kept) in [("81920", false), ("140000", true)] {
        let gateway = Gateway::new(vec![read("long.pdf"), text("Read.")]);
        let mut command = scene.command(&gateway);
        command.env("PSYCHE_CONTEXT_WINDOW", window);
        let args = ["run", "--session", window, "--model", MODEL, "Read it."];
        let out = command.args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let sent = gateway.requests();
        let full = "would leave no room for an answer in the context of gpt-6.3-astra";
        assert_eq!(!result(&sent[1]).contains(full), kept, "{window}");
    }
}

#[test]
fn a_program_is_told_that_it_cannot_look_at_a_file() {
    let scene = Scene::new();
    let code = r#"const r = await tools.call("read", {path: "rose.png"}); return r.error;"#;
    let replies = [
        call("run_code", json!({ "code": code })),
        text("I will look."),
    ];
    let sent = scene.turn("work", MODEL, false, &replies);
    let input = sent[1]["input"].to_string();
    assert!(
        input.contains("a program cannot look at it. Call the tool directly."),
        "{input}"
    );
    assert!(!input.contains("base64"));
    assert!(scene.originals().is_empty());
}

/// One answer with several calls at once.
fn together(calls: &[(&str, Value)]) -> String {
    let output: Vec<_> = (calls.iter().enumerate())
        .map(|(at, (tool, args))| {
            let id = format!("call-{at}");
            json!({"type":"function_call","call_id":id,"name":tool,"arguments":args.to_string()})
        })
        .collect();
    let event = json!({"type":"response.completed","response":{"output":output}});
    format!("data: {event}\n\n")
}

#[test]
fn files_of_one_step_count_together() {
    let scene = Scene::new();
    for name in ["a.pdf", "b.pdf"] {
        let path = scene.path("work").join(name);
        fs::write(&path, PDF).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        // Half of the context and a little more.
        file.set_len(2 << 20).unwrap();
    }
    let both = [
        ("read", json!({"path":"a.pdf"})),
        ("read", json!({"path":"b.pdf"})),
    ];
    let gateway = Gateway::new(vec![together(&both), text("One of them.")]);
    let mut command = scene.command(&gateway);
    command.env("PSYCHE_CONTEXT_WINDOW", "140000");
    let args = ["run", "--session", "work", "--model", MODEL, "Compare."];
    let out = command.args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let sent = gateway.requests();
    assert!(result(&sent[1]).contains("b.pdf · PDF: with the other files"));
    assert_eq!(scene.originals().len(), 1);
}

#[test]
fn two_lookups_at_once_bring_one_copy() {
    let scene = Scene::new();
    let said = scene.attach();
    let look = ("look_back", json!({ "seq": said }));
    let replies = [
        text("They sent a plan."),
        together(&[look.clone(), look]),
        text("Once."),
    ];
    let sent = scene.turn("work", MODEL, true, &replies);
    assert_eq!(count(&sent[2], &plan()), 1);
    assert!(result(&sent[2]).contains("[plan.pdf · PDF · still attached]"));
}
