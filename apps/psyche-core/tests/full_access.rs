// SPDX-License-Identifier: AGPL-3.0-only
//! What `--allow all` and `--unconfined` change, from the command line to the
//! provider's requests. Every reply is scripted.
mod support;

use psys_session_journal::Sessions;
use psys_types::{Entry, How, Item, Owner, SessionKey};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use support::Gateway;

const CHECK: &str = "Files changed after the last successful check.";
const PIVOT: &str = "failed 3 times with the same problem";
const NOW_FULL: &str = "Shell commands now run without the sandbox";
const NOW_CONFINED: &str = "Shell commands now run in a sandbox";

fn reply(output: Value) -> String {
    let done = json!({"type":"response.completed","response":{"output":[output]}});
    format!("data: {done}\n\n")
}

fn call(id: &str, name: &str, args: Value) -> String {
    reply(json!({"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}))
}

fn answer() -> String {
    reply(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"finished"}]}))
}

struct Scene {
    home: tempfile::TempDir,
    work: PathBuf,
}

impl Scene {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().canonicalize().unwrap().join("work");
        fs::create_dir(&work).unwrap();
        Self { home, work }
    }

    fn run(&self, gateway: &Gateway, args: &[&str]) -> Output {
        self.command(gateway, args).output().unwrap()
    }

    fn command(&self, gateway: &Gateway, args: &[&str]) -> Command {
        let mut command = support::binary();
        command
            .current_dir(&self.work)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.home.path().join("home"))
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .env("PSYCHE_FORMAT", "openai-responses")
            .args(["run", "--model", "fixture", "--session", "job"])
            .args(["--engines", "pieria"])
            .args(args)
            .arg("Build it.");
        command
    }

    fn items(&self) -> Vec<Item> {
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "job".into(),
        };
        let db = Sessions::at(self.home.path().join("home/sessions"));
        db.entries(&key).unwrap().items
    }

    fn result(&self, call: &str) -> (How, String) {
        self.items()
            .iter()
            .find_map(|item| match &item.event {
                Entry::ToolResult { id, how, text, .. } if id == call => Some((*how, text.clone())),
                _ => None,
            })
            .unwrap()
    }
}

fn count(request: &Value, text: &str) -> usize {
    request["input"].to_string().matches(text).count()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn allow_all_works_like_a_terminal_and_asks_once_for_a_check() {
    let scene = Scene::new();
    let job = scene.work.join("src/job.py");
    let outside = scene.home.path().canonicalize().unwrap().join("report");
    let command = format!(
        "chmod 755 src/job.py && python3 src/job.py > {} && git init -q . && openssl version",
        outside.display()
    );
    let replies = vec![
        // The opening states this folder. Naming it is not a leak.
        call("list", "ls", json!({"path": scene.work})),
        call(
            "save",
            "write",
            json!({"path": job, "content": "print(6*7)\n"}),
        ),
        // An early answer. The reminder must continue the same run.
        answer(),
        call("check", "shell", json!({"command": command})),
        answer(),
    ];
    let mut replies = replies.into_iter();
    let raw = Arc::new(Mutex::new(Vec::new()));
    let capture = raw.clone();
    let gateway = Gateway::routed(5, move |bytes| {
        capture.lock().unwrap().push(bytes.to_vec());
        replies.next()
    });
    let output = scene.run(&gateway, &["--allow", "all"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"finished\n");
    for id in ["list", "save", "check"] {
        let (how, text) = scene.result(id);
        assert_eq!(how, How::Done, "{id}: {text}");
    }
    assert_eq!(fs::read_to_string(&outside).unwrap(), "42\n");
    assert_eq!(mode(&job), 0o755);
    assert!(scene.work.join(".git").is_dir());

    let requests = gateway.requests();
    assert_eq!(requests.len(), 5);
    let seen: Vec<_> = requests.iter().map(|r| count(r, CHECK)).collect();
    assert_eq!(seen, [0, 0, 0, 1, 1]);
    // The code kit and its discipline open the prefix, which never changes.
    let fixed = requests[0]["instructions"].as_str().unwrap();
    for part in [
        "# Target: code",
        "A failed check or an obstacle is not a reason to stop.",
        "Never finish while a requirement is unmet or unverified.",
    ] {
        assert_eq!(fixed.matches(part).count(), 1, "{part}");
    }
    let shell = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "shell")
        .unwrap()
        .to_string();
    assert!(shell.contains("unrestricted") && shell.contains("package managers"));
    let raw = raw.lock().unwrap();
    let text = std::str::from_utf8(&raw[0]).unwrap();
    let boundary = text.find("\"input\":[").unwrap();
    for (bytes, request) in raw.iter().zip(&requests) {
        assert_eq!(&bytes[..boundary], &raw[0][..boundary]);
        assert_eq!(request["tools"], requests[0]["tools"]);
    }
    for pair in requests.windows(2) {
        let (old, new) = (&pair[0]["input"], &pair[1]["input"]);
        let old = old.as_array().unwrap();
        assert_eq!(&new.as_array().unwrap()[..old.len()], old);
    }
}

#[test]
fn shell_edits_need_a_check_that_looking_does_not_give() {
    let scene = Scene::new();
    let shell = |id, command: &str| call(id, "shell", json!({"command": command}));
    let gateway = Gateway::new(vec![
        shell("save", "cat > job.py <<'EOF'\nprint(6 * 7)\nEOF"),
        shell("look", "ls -la && cat job.py"),
        answer(),
        // Looking again after the reminder ends the run all the same.
        shell("again", "ls"),
        answer(),
    ]);
    let output = scene.run(&gateway, &["--allow", "all"]);
    assert!(output.status.success(), "{output:?}");
    let seen: Vec<_> = gateway.requests().iter().map(|r| count(r, CHECK)).collect();
    assert_eq!(seen, [0, 0, 0, 1, 1]);

    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        shell("save", "echo 'print(6 * 7)' > job.py"),
        shell("check", "python3 job.py | tail -1"),
        shell("look", "git status; ls"),
        answer(),
    ]);
    let output = scene.run(&gateway, &["--allow", "all"]);
    assert!(output.status.success(), "{output:?}");
    let seen: Vec<_> = gateway.requests().iter().map(|r| count(r, CHECK)).collect();
    assert_eq!(seen, [0, 0, 0, 0]);
}

#[test]
fn granting_the_shell_alone_keeps_the_sandbox_and_records_its_denials() {
    let script = json!({"command": "python3 -c 'open(\"made\", \"w\")' | cat"});
    for unconfined in [false, true] {
        let scene = Scene::new();
        let gateway = Gateway::new(vec![
            call("go", "shell", script.clone()),
            answer(),
            // Saving the file asks for a check.
            answer(),
        ]);
        let mut args = vec!["--allow", "shell"];
        if unconfined {
            args.push("--unconfined");
        }
        let output = scene.run(&gateway, &args);
        assert!(output.status.success(), "{output:?}");
        let (how, text) = scene.result("go");
        // The model reads the refusal. Bash also reports it as a failure, while
        // a smaller sandboxed shell only knows how `cat` ended.
        assert!(
            how == How::Done || (how == How::Failed && !unconfined),
            "{text}"
        );
        // macOS and Linux word the refusal differently.
        let refused = text.contains("not permitted") || text.contains("Permission denied");
        assert_eq!(refused, !unconfined, "{text}");
        assert_eq!(scene.work.join("made").exists(), unconfined);
    }
    // Lifting the sandbox approves nothing.
    let scene = Scene::new();
    let gateway = Gateway::new(vec![call("go", "shell", script), answer()]);
    scene.run(&gateway, &["--unconfined"]);
    assert!(!matches!(scene.result("go").0, How::Done | How::Failed));
    assert!(!scene.work.join("made").exists());
}

#[test]
fn three_failures_suggest_another_approach_within_the_same_run() {
    let scene = Scene::new();
    let fail = |id| call(id, "shell", json!({"command": "./absent"}));
    let gateway = Gateway::new(vec![fail("a"), fail("b"), fail("c"), answer()]);
    let output = scene.run(&gateway, &["--allow", "all"]);
    assert!(output.status.success(), "{output:?}");
    let seen: Vec<_> = gateway.requests().iter().map(|r| count(r, PIVOT)).collect();
    assert_eq!(seen, [0, 0, 0, 1]);
}

#[test]
fn a_reopened_session_hears_when_its_access_changes() {
    let scene = Scene::new();
    let gateway = Gateway::new((0..4).map(|_| answer()).collect());
    let confined = &["--allow", "shell"][..];
    let full = &["--allow", "all"][..];
    for args in [confined, full, full, confined] {
        assert!(scene.run(&gateway, args).status.success());
    }
    let requests = gateway.requests();
    let seen: Vec<_> = requests
        .iter()
        .map(|r| (count(r, NOW_FULL), count(r, NOW_CONFINED)))
        .collect();
    assert_eq!(seen, [(0, 0), (1, 0), (1, 0), (1, 1)]);
    for request in &requests {
        assert_eq!(request["tools"], requests[0]["tools"]);
        assert_eq!(request["instructions"], requests[0]["instructions"]);
    }
}

#[test]
fn a_product_without_a_shell_still_compares_its_file_access() {
    let scene = Scene::new();
    let product = scene.home.path().join("product");
    let preset = Path::new(env!("CARGO_MANIFEST_DIR")).join("preset");
    copy(&preset, &product);
    let agent = product.join("agents/core.yaml");
    let text = fs::read_to_string(&agent).unwrap();
    let text = text.split("capabilities:").next().unwrap();
    fs::write(&agent, format!("{text}tools: [read, write]\n")).unwrap();
    let gateway = Gateway::new((0..3).map(|_| answer()).collect());
    for args in [&["--unconfined"][..], &["--unconfined"], &[]] {
        let mut command = scene.command(&gateway, args);
        let output = command.env("PSYCHE_PRODUCT", &product).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let seen: Vec<_> = gateway
        .requests()
        .iter()
        .map(|r| (count(r, NOW_FULL), count(r, NOW_CONFINED)))
        .collect();
    assert_eq!(seen, [(0, 0), (0, 0), (0, 1)]);
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}
