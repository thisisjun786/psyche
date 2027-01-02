// SPDX-License-Identifier: AGPL-3.0-only
//! Reading back what summaries replaced, in the installed program: exact after
//! several of them, gone after a withdrawal, and never a change to what the
//! provider has already cached.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_outlets::Store;
use psys_session_journal::Session;
use psys_types::{Block, Entry, Format, Item, Note, Owner, RunId, Seen, SessionKey};
use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use support::Gateway;

const ERROR: &str = "error[E0599]: no method named `frobnicate` found for struct `Widget` 오류";

fn call(tool: &str, args: Value) -> String {
    rpc::reply(Format::Responses, Some(("call", tool, args)))
}

fn text(words: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":words}]
    }]}});
    format!("data: {event}\n\n")
}

fn key(session: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: session.into(),
    }
}

struct Scene(tempfile::TempDir);

impl Scene {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        Self(root)
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn command(&self, gateway: &Gateway) -> Command {
        let mut command = support::binary();
        command
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .current_dir(self.root().join("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.root().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        command
    }

    /// What memory adds to a conversation when it recalls these words of another.
    fn recall(&self, into: &str, from: &str, seq: u64) {
        let sessions = psys_session_journal::Sessions::at(self.root().join("home/sessions"));
        let gate = psys_kit::hands::gate();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let open = |name: &str| {
            let store = sessions.resume(&key(name)).unwrap();
            rt.block_on(Session::open(key(name), RunId(1), &gate, store))
                .unwrap()
        };
        let original = open(from);
        let item = original.items().unwrap().iter().find(|i| i.seq == seq);
        let item = item.unwrap();
        let Entry::Words(words) = &item.event else {
            panic!("{item:?}")
        };
        let note = Note {
            text: format!("Heard earlier: {}", words.text),
            from: vec![original.line_source(item, 0)],
            seen: Seen::ModelOnly,
        };
        let mut session = open(into);
        let last = session.items().unwrap().last().unwrap().run;
        session.enter_run(&key(into), last, &gate).unwrap();
        rt.block_on(session.record(Entry::Note("moirai.heard".into(), note)))
            .unwrap();
    }

    /// One message in a process of its own, after a summary if `compact`.
    fn turn(&self, session: &str, compact: bool, words: &str, replies: &[String]) -> Vec<Value> {
        let gateway = Gateway::new(replies.to_vec());
        let mut command = self.command(&gateway);
        let mut rpc = Rpc::spawn(command.args(["rpc", "--session", session, "--model", "fixture"]));
        rpc.until("ready");
        if compact {
            rpc.send(json!({"type":"compact","id":2}));
            rpc.until("compact_planned");
        }
        rpc.prompt(words);
        let mut shortened = false;
        loop {
            let event = rpc.next_event(Instant::now() + Duration::from_secs(15));
            match event["type"].as_str() {
                Some("shortened") => shortened = true,
                Some("done") => break,
                Some("error" | "failure") => panic!("{event}"),
                _ => {}
            }
        }
        assert!(shortened || !compact);
        rpc.finish(0);
        let sent = gateway.requests();
        assert_eq!(sent.len(), replies.len());
        sent
    }

    fn forget(&self, session: &str, seq: u64) {
        let gateway = Gateway::new(vec![]);
        let mut command = self.command(&gateway);
        let mut rpc = Rpc::spawn(command.args(["rpc", "--session", session, "--model", "fixture"]));
        rpc.until("ready");
        rpc.send(json!({"type":"forget","id":9,"seq":seq}));
        rpc.until("forgotten");
        rpc.finish(0);
    }

    fn items(&self, session: &str) -> Vec<Item> {
        let sessions = psys_session_journal::Sessions::at(self.root().join("home/sessions"));
        sessions.entries(&key(session)).unwrap().items
    }

    fn journals(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.root().join("home/sessions")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }
}

/// What the last tool call of a request answered.
fn result(request: &Value) -> String {
    let input = request["input"].as_array().unwrap();
    let output = &input
        .iter()
        .rev()
        .find(|item| item["type"] == "function_call_output")
        .unwrap()["output"];
    let output = output.as_str().unwrap();
    let (_, rest) = output.split_once(">>>\n").unwrap();
    rest.rsplit_once("\n<<<").unwrap().0.into()
}

fn seq_of(items: &[Item], wanted: impl Fn(&Entry) -> bool) -> u64 {
    items.iter().find(|item| wanted(&item.event)).unwrap().seq
}

fn tools(request: &Value) -> Vec<&str> {
    let tools = request["tools"].as_array().unwrap().iter();
    tools.map(|tool| tool["name"].as_str().unwrap()).collect()
}

/// Every byte of `before` stands at the front of `after`.
fn extends(before: &Value, after: &Value) {
    for (name, value) in before.as_object().unwrap() {
        if name != "input" {
            assert_eq!(after[name].to_string(), value.to_string(), "{name}");
        }
    }
    let input = |request: &Value| {
        let items = request["input"].as_array().unwrap().iter();
        items.map(Value::to_string).collect::<Vec<_>>()
    };
    let (before, after) = (input(before), input(after));
    assert!(after.len() > before.len() && after.starts_with(&before));
}

/// A failed build at the first turn, two summaries, and one message between.
fn twice_summarized() -> Scene {
    let scene = Scene::new();
    let script = format!(
        "for i in $(seq 200); do echo \"compiling unit $i\"; done; echo '{ERROR}'; echo 'build stopped'; exit 1"
    );
    fs::write(scene.root().join("work/build.sh"), script).unwrap();
    let shell = call("shell", json!({"command":"sh build.sh"}));
    scene.turn("work", false, "Build it.", &[shell, text("It failed.")]);
    scene.turn(
        "work",
        true,
        "Look at the tests.",
        &[text("The build failed."), text("They need the build.")],
    );
    scene
}

#[test]
fn an_exact_error_line_is_found_after_two_summaries_without_changing_the_prefix() {
    let scene = twice_summarized();
    let output = seq_of(
        &scene.items("work"),
        |event| matches!(event, Entry::ToolResult { text, .. } if text.contains(ERROR)),
    );
    let sent = scene.turn(
        "work",
        true,
        "What was the exact error?",
        &[
            text("Two handoffs later."),
            call("look_back", json!({"query":"NO METHOD named"})),
            call(
                "look_back",
                json!({"seq":output,"offset":3000,"limit":2000}),
            ),
            text("That one."),
        ],
    );
    let [_, asked, found, read] = &sent[..] else {
        panic!()
    };
    // The summary says how to get it and holds none of it.
    let first = asked.to_string();
    assert!(!first.contains("frobnicate") && first.contains("Two handoffs later."));
    assert_eq!(first.matches("Use look_back to find and read").count(), 1);
    let shown = result(found);
    assert!(shown.contains(ERROR), "{shown}");
    assert!(shown.contains(&format!("[seq {output} | shell result, failed | bytes ")));
    let page = result(read);
    assert!(page.starts_with(&format!(
        "[seq {output} | shell result, failed | bytes 3000-"
    )));
    assert!(
        page.contains(ERROR) && page.contains("remaining: 0"),
        "{page}"
    );
    // Both calls only added to the end of the request.
    extends(asked, found);
    extends(found, read);
}

#[test]
fn a_saved_session_keeps_the_tools_it_opened_with() {
    let scene = Scene::new();
    scene.turn("work", false, "My lamp is amber.", &[text("Noted.")]);
    // The opening as a version without this tool wrote it.
    let journals = scene.journals();
    let holds = |path: &&PathBuf| {
        path.extension().is_some_and(|end| end == "jsonl")
            && fs::read_to_string(path).unwrap().contains("work_list")
    };
    let path = journals.iter().find(holds).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let store = |path: &Path| psys_session_journal::FileStore::open(path).unwrap();
        let mut lines = store(path).open(key("work")).await.unwrap().lines;
        let mut opening: Value = serde_json::from_str(&lines[0].0).unwrap();
        let data = &mut opening["item"]["data"];
        let later = ["look_back", "tool_help"];
        let own = |tool: &Value| !later.iter().any(|one| tool == one || tool["name"] == *one);
        for tools in ["/tools", "/grant/tools"] {
            let tools = data.pointer_mut(tools).unwrap().as_array_mut().unwrap();
            let before = tools.len();
            tools.retain(own);
            assert_eq!(tools.len(), before - later.len());
        }
        lines[0].0 = opening.to_string();
        let old = path.with_extension("old");
        let to = store(&old);
        let mut opened = to.open(key("work")).await.unwrap();
        to.append(&mut opened.writer, 0, &lines).await.unwrap();
        drop(opened);
        fs::rename(old, path).unwrap();
    });

    let again = scene.turn("work", false, "Go on.", &[text("Gladly.")]);
    assert!(tools(&again[0]).contains(&"work_list"));
    assert!(!again[0].to_string().contains("look_back"));
    let sent = scene.turn(
        "work",
        true,
        "And now?",
        &[
            text("Handoff."),
            call("look_back", json!({"query":"amber"})),
            text("Nothing."),
        ],
    );
    assert_eq!(tools(&sent[1]), tools(&again[0]));
    // Nothing promises a tool that is not there, and the call finds none.
    assert!(!sent[1].to_string().contains("look_back"));
    assert!(!result(&sent[2]).contains("amber"));
}

#[test]
fn a_withdrawn_message_leaves_no_trace_in_searches_pages_restarts_or_forks() {
    const SAID: &str =
        "The first shelf is empty. My locker combination is marigold-seventeen today. Thanks.";
    let scene = Scene::new();
    scene.turn("work", false, SAID, &[text("Noted.")]);
    let said = seq_of(
        &scene.items("work"),
        |event| matches!(event, Entry::Words(words) if words.text == SAID),
    );
    // One call quotes the middle of the sentence, the other a page of it.
    let sent = scene.turn(
        "work",
        true,
        "Which one was it?",
        &[
            text("The person described a shelf."),
            call("look_back", json!({"query":"marigold"})),
            call("look_back", json!({"seq":said,"offset":40,"limit":24})),
            text("I found it."),
        ],
    );
    assert!(result(&sent[2]).contains("marigold-seventeen"));
    assert!(result(&sent[3]).contains("ion is marigold"));
    let gateway = Gateway::new(vec![]);
    let forked = scene
        .command(&gateway)
        .args(["fork", "work", "copy"])
        .output()
        .unwrap();
    assert!(forked.status.success(), "{forked:?}");

    scene.forget("work", said);
    for session in ["work", "copy"] {
        for item in scene.items(session) {
            let shown = format!("{:?}", item.event);
            assert!(!shown.contains("arigold"), "{session} {shown}");
        }
    }
    for path in scene.journals() {
        let kept = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
        assert!(!kept.contains("arigold"), "{}", path.display());
    }
    for session in ["work", "copy"] {
        let sent = scene.turn(
            session,
            false,
            "Look again.",
            &[
                text("Only the acknowledgement remains."),
                call("look_back", json!({"query":"combination"})),
                call("look_back", json!({"seq":said})),
                call("look_back", json!({"query":"shelf"})),
                text("It is gone."),
            ],
        );
        assert!(!format!("{sent:?}").contains("arigold"));
        assert!(
            sent[1]
                .to_string()
                .contains("Only the acknowledgement remains.")
        );
        assert!(
            result(&sent[2]).contains("No match"),
            "{}",
            result(&sent[2])
        );
        assert!(result(&sent[3]).contains("No message or result to read"));
        // Earlier results of this tool are no source either.
        assert!(!result(&sent[4]).contains("first shelf"));
    }
}

#[test]
fn the_model_deletes_messages_of_this_and_an_earlier_conversation() {
    const OLD: &str = "My locker combination is marigold-seventeen today.";
    let scene = Scene::new();
    scene.turn("old", false, OLD, &[text("I noted marigold-seventeen.")]);
    scene.turn("old", false, "The ferry leaves at nine.", &[text("OK.")]);
    let again = "As I said, marigold-seventeen opens the locker.";
    scene.turn("work", false, again, &[text("Thanks.")]);
    let words = |session: &str, text: &str| {
        seq_of(
            &scene.items(session),
            |event| matches!(event, Entry::Words(words) if words.text == text),
        )
    };
    let (old, here) = (words("old", OLD), words("work", again));
    // A conversation that only looked for it holds a copy of its own.
    let search = call("delete_messages", json!({"find":"marigold"}));
    let sent = scene.turn(
        "search",
        false,
        "What do I open?",
        &[search, text("A door.")],
    );
    assert!(result(&sent[1]).contains(OLD));
    // Memory brought the words into one more conversation, which the model reads.
    scene.turn("heard", false, "Hello.", &[text("Hello.")]);
    scene.recall("heard", "old", old);
    let sent = scene.turn("heard", false, "And now?", &[text("Nothing.")]);
    assert!(sent[0].to_string().contains(OLD));
    let answer = scene
        .items("old")
        .iter()
        .find(|item| format!("{:?}", item.event).contains("I noted"))
        .unwrap()
        .seq;
    let order = |session: &str| {
        let items = scene.items(session);
        items.iter().map(|item| item.seq).collect::<Vec<_>>()
    };
    let before = order("old");
    let sent = scene.turn(
        "work",
        false,
        "Clean up the locker thing in every conversation, please.",
        &[
            call("delete_messages", json!({"find":"marigold"})),
            call(
                "delete_messages",
                json!({"delete":[{"seq":here},{"session":"old","seq":old},
                    {"session":"old","seq":answer},{"session":"old","seq":9999}]}),
            ),
            text("I deleted them."),
        ],
    );
    assert!(tools(&sent[0]).contains(&"delete_messages"));
    let found = result(&sent[1]);
    for place in [
        format!("this conversation | seq {here} "),
        format!("session \"old\" | seq {old} "),
        format!("session \"old\" | seq {answer} "),
    ] {
        assert!(found.contains(&place), "{place}: {found}");
    }
    let done = result(&sent[2]);
    // The very next request of the open conversation is without them.
    assert!(!sent[2].to_string().contains("arigold"), "{}", sent[2]);
    let (deleted, failed) = done.split_once("Not deleted:").unwrap();
    assert!(deleted.contains(&format!("seq {here}")) && deleted.contains("session \"old\""));
    assert!(failed.contains("seq 9999") && !failed.contains(&format!("seq {old} ")));
    // The words are in no file, and the order of what happened stays.
    for path in scene.journals() {
        let kept = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
        assert!(!kept.contains("arigold"), "{}", path.display());
    }
    assert_eq!(order("old"), before);
    for session in ["work", "old", "heard"] {
        let sent = scene.turn(
            session,
            false,
            "What is left?",
            &[
                call("delete_messages", json!({"find":"ferry"})),
                call("delete_messages", json!({"find":"combination is"})),
                text("The ferry."),
            ],
        );
        assert!(!format!("{sent:?}").contains("arigold"));
        assert!(result(&sent[1]).contains("The ferry leaves at nine."));
        assert!(result(&sent[2]).contains("No message has these words"));
    }
}

#[test]
fn a_large_korean_result_is_read_whole_in_bounded_pages() {
    let scene = Scene::new();
    let whole: String = (0..4_000)
        .map(|line| format!("{line}번째 줄 가나다라 🍊\n"))
        .collect();
    assert!(whole.len() > 2 * 48 * 1024);
    fs::write(scene.root().join("work/long.txt"), &whole).unwrap();
    let cat = call("shell", json!({"command":"cat long.txt"}));
    let sent = scene.turn("work", false, "Show it.", &[cat, text("Shown.")]);
    let items = scene.items("work");
    let output = seq_of(&items, |event| matches!(event, Entry::ToolResult { .. }));
    let stored = items
        .iter()
        .find_map(|item| match &item.event {
            Entry::ToolResult { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(stored.contains(whole.trim_end()));
    // The part on screen names the place of the rest, and only its size.
    let shown = result(&sent[1]);
    let notice = format!("Use look_back with seq {output} and offset 0 to read them.]");
    assert!(
        shown.len() < 50 * 1024 && shown.contains(&notice),
        "{}",
        &shown[..300]
    );

    let mut read = String::new();
    let mut next = Some(0);
    while let Some(offset) = next {
        let sent = scene.turn(
            "work",
            false,
            "More.",
            &[
                call(
                    "look_back",
                    json!({"seq":output,"offset":offset,"limit":32 * 1024 }),
                ),
                text("Read."),
            ],
        );
        let page = result(&sent[1]);
        assert!(page.len() <= 32 * 1024 + 256, "{}", page.len());
        let (head, part) = page.split_once("]\n").unwrap();
        read.push_str(part);
        next = head
            .split_once("next_offset: ")
            .map(|(_, offset)| offset.parse().unwrap());
        assert!(
            head.contains(&format!("remaining: {}", stored.len() - read.len())),
            "{head}"
        );
        assert!(next.is_none_or(|next| next == read.len()));
    }
    assert_eq!(read, stored);
}

#[test]
fn reasoning_never_comes_back() {
    let scene = Scene::new();
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"reasoning","id":"r1","encrypted_content":"c2VjcmV0LW9wYXF1ZQ",
         "summary":[{"type":"summary_text","text":"hidden marmalade idea"}]},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fine."}]}
    ]}});
    scene.turn("work", false, "Hello.", &[format!("data: {event}\n\n")]);
    let answer = scene
        .items("work")
        .iter()
        .find(|item| matches!(&item.event, Entry::Answer { answer, .. } if answer.blocks.iter().any(|b| !matches!(b, Block::Text(_)))))
        .map(|item| item.seq)
        .expect("the reasoning is recorded");
    let sent = scene.turn(
        "work",
        true,
        "And?",
        &[
            text("Handoff."),
            call("look_back", json!({"query":"marmalade"})),
            call("look_back", json!({"seq":answer})),
            text("Done."),
        ],
    );
    assert!(result(&sent[2]).contains("No match"));
    let read = result(&sent[3]);
    assert!(read.ends_with("\nFine."), "{read}");
}
