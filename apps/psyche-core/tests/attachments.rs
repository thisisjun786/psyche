// SPDX-License-Identifier: AGPL-3.0-only
//! Files of the command line, from the option to the request and back out.
#[allow(dead_code)]
mod support;

use base64::{Engine, engine::general_purpose::STANDARD};
use psys_session_journal::Sessions;
use psys_types::{Entry, Message, Owner, SessionKey};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Output, Stdio},
    sync::{Arc, Mutex},
};
use support::Gateway;

const PDF: &[u8] = b"%PDF-1.7 \x00\xff the lilac plan";
const MODEL: &str = "gpt-6.2-sol";

fn reply(text: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    format!("data: {event}\n\n")
}

struct Chat {
    dir: tempfile::TempDir,
    gateway: Gateway,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Chat {
    fn new() -> Self {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let gateway = Gateway::observed(vec![reply("DONE"); 10], move |bytes| {
            seen.lock().unwrap().push(bytes.to_vec());
            true
        });
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        fs::write(dir.path().join("work/report.pdf"), PDF).unwrap();
        Self {
            dir,
            gateway,
            bodies,
        }
    }

    fn command(&self, mode: &str, model: &str) -> std::process::Command {
        let mut cmd = support::binary();
        cmd.current_dir(self.dir.path().join("work"))
            .env("PSYCHE_HOME", self.dir.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", self.gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_ENGINES", "none")
            .args([mode, "--model", model, "--session", "case"]);
        cmd
    }

    fn run(&self, model: &str, input: &[&str]) -> Output {
        self.command("run", model).args(input).output().unwrap()
    }

    fn ok(&self, model: &str, input: &[&str]) -> String {
        let out = self.run(model, input);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn words(&self) -> Vec<Message> {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "case".into(),
        };
        let items = self.sessions().history(&key).unwrap();
        items
            .into_iter()
            .filter_map(|item| match item.event {
                Entry::Words(words) => Some(words),
                _ => None,
            })
            .collect()
    }

    fn sessions(&self) -> Sessions {
        Sessions::at(self.dir.path().join("sessions"))
    }

    fn originals(&self) -> Vec<PathBuf> {
        let owners = fs::read_dir(self.dir.path().join("sessions")).unwrap();
        owners
            .filter_map(|owner| fs::read_dir(owner.unwrap().path().join("files")).ok())
            .flatten()
            .map(|file| file.unwrap().path())
            .filter(|path| !path.ends_with(".lock"))
            .collect()
    }

    fn sent(&self) -> Vec<Vec<u8>> {
        self.bodies.lock().unwrap().clone()
    }
}

fn file_part() -> Value {
    let data = format!("data:application/pdf;base64,{}", STANDARD.encode(PDF));
    json!({"type":"input_file","filename":"report.pdf","file_data":data})
}

/// Everything up to the end of the last message of a request.
fn front(body: &[u8]) -> &[u8] {
    body.strip_suffix(b"]}").unwrap()
}

#[test]
fn a_document_is_sent_and_a_restart_repeats_the_same_bytes() {
    let chat = Chat::new();
    chat.ok(MODEL, &["--file", "report.pdf", "Summarize it."]);
    let words = chat.words();
    assert_eq!(words[0].text, "[attached: report.pdf]\nSummarize it.");
    assert_eq!(words[0].files[0].name, "report.pdf");
    assert_eq!(chat.originals().len(), 1);
    assert_eq!(fs::read(&chat.originals()[0]).unwrap(), PDF);
    let request = chat.gateway.requests()[0]["input"].to_string();
    assert!(request.contains(&file_part().to_string()), "{request}");

    // The file of the person can go. The conversation has its own.
    fs::remove_file(chat.dir.path().join("work/report.pdf")).unwrap();
    chat.ok(MODEL, &["And the last page?"]);
    let sent = chat.sent();
    assert!(
        sent[1].starts_with(front(&sent[0])),
        "a restart changed what was sent before"
    );
}

#[test]
fn a_file_that_the_model_cannot_read_is_refused_before_anything_is_kept() {
    let chat = Chat::new();
    let out = chat.run("fixture", &["--file", "report.pdf", "Summarize it."]);
    assert!(!out.status.success());
    let shown = String::from_utf8(out.stderr).unwrap();
    for part in ["report.pdf", "fixture cannot read", "GPT models"] {
        assert!(shown.contains(part), "{shown}");
    }
    assert!(chat.words().is_empty());
    assert!(chat.originals().is_empty());
    assert!(chat.gateway.requests().is_empty());
    // The same session goes on.
    chat.ok("fixture", &["Hello."]);
}

#[test]
fn a_conversation_goes_on_with_a_model_that_cannot_read_its_files() {
    let chat = Chat::new();
    chat.ok(MODEL, &["--file", "report.pdf", "Summarize it."]);
    let ask = |current: &str, model: &str, text: &str| {
        let mut child = chat
            .command("rpc", current)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(
            input,
            "{}",
            json!({"type":"change_model","id":1,"model":model})
        )
        .unwrap();
        writeln!(input, "{}", json!({"type":"prompt","id":2,"text":text})).unwrap();
        drop(input);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let out = String::from_utf8(out.stdout).unwrap();
        assert!(!out.contains(r#""type":"error""#), "{out}");
    };
    ask(MODEL, "fixture", "What did it say?");
    let requests = chat.gateway.requests();
    let last = requests.last().unwrap();
    assert_eq!(last["model"], "fixture");
    let input = last["input"].to_string();
    assert!(
        input.contains("[report.pdf · PDF · unsupported by this model]"),
        "{input}"
    );
    assert!(input.contains("What did it say?") && !input.contains("input_file"));
    // The original is still there for a model that reads it.
    ask("fixture", MODEL, "Read it again.");
    let input = chat.gateway.requests().last().unwrap()["input"].to_string();
    assert!(input.contains(&file_part().to_string()), "{input}");
}

#[test]
fn forgetting_a_file_deletes_its_original_and_ends_its_sending() {
    let chat = Chat::new();
    chat.ok(MODEL, &["--file", "report.pdf"]);
    let hash = chat.words()[0].files[0].sha256.clone();
    let asked = chat
        .command("run", MODEL)
        .arg("Forget the file report.pdf.")
        .output()
        .unwrap();
    assert!(!asked.status.success(), "{asked:?}");
    let question = String::from_utf8(asked.stdout).unwrap();
    assert!(question.contains("Reply yes or no"), "{question}");
    assert_eq!(chat.originals().len(), 1);
    let receipt = chat.ok(MODEL, &["Forget message 2."]);
    assert!(receipt.contains("Forgot message"), "{receipt}");
    assert!(chat.originals().is_empty(), "{:?}", chat.originals());
    assert!(chat.words()[0].files.is_empty());
    for owner in fs::read_dir(chat.dir.path().join("sessions")).unwrap() {
        let Ok(files) = fs::read_dir(owner.unwrap().path()) else {
            continue;
        };
        for path in files.map(|file| file.unwrap().path()) {
            let text = fs::read(&path).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&text).contains(&hash), "{path:?}");
        }
    }
    chat.ok(MODEL, &["Hello again."]);
    let input = chat.gateway.requests().last().unwrap()["input"].to_string();
    assert!(!input.contains("report.pdf"), "{input}");
}

#[test]
fn a_chat_attaches_the_files_of_its_first_message_only() {
    let chat = Chat::new();
    let out = chat
        .command("chat", MODEL)
        .args(["--file", "report.pdf", "Summarize it."])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    chat.ok(MODEL, &["Thanks."]);
    let counts: Vec<_> = chat.words().iter().map(|words| words.files.len()).collect();
    assert_eq!(counts, [1, 0]);
}

#[test]
fn a_new_file_that_fits_is_taken_and_an_older_one_makes_room_for_it() {
    let chat = Chat::new();
    let work = chat.dir.path().join("work");
    // Pictures cost few tokens, so nothing is summarized here.
    let picture = |name: &str, size: usize| {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(size << 20, b' ');
        fs::write(work.join(name), bytes).unwrap();
    };
    picture("old.png", 24);
    picture("new.png", 22);
    picture("huge.png", 46);
    chat.ok(MODEL, &["--file", "old.png", "Read this."]);
    chat.ok(MODEL, &["--file", "new.png", "And this."]);
    let requests = chat.gateway.requests();
    let input = requests.last().unwrap()["input"].to_string();
    assert_eq!(input.matches("data:image/png;base64,").count(), 1);
    assert!(!input.contains("[new.png"));
    assert!(input.contains("[old.png · image · left out, over the size limit of this model]"));
    // Both are still in the conversation, and the earlier request had the first one.
    assert!(
        requests[0]["input"]
            .to_string()
            .contains("data:image/png;base64,")
    );
    assert_eq!(chat.words().len(), 2);

    // Two files of one message that never fit together are refused as before.
    let out = chat.run(MODEL, &["--file", "old.png", "--file", "new.png", "Both."]);
    assert!(!out.status.success());
    assert!(
        !chat
            .run(MODEL, &["--file", "huge.png", "This."])
            .status
            .success()
    );
    assert_eq!(chat.words().len(), 2);
}
