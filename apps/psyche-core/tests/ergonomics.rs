// SPDX-License-Identifier: AGPL-3.0-only
//! Ordinary coding with the installed program: the samples of
//! `contracts/ergonomics` and everyday folder layouts pass through unchanged,
//! and nothing asks. Every reply is scripted.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};
use support::Gateway;

const SAMPLES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../contracts/ergonomics/text"
);

fn samples() -> Vec<(String, String)> {
    let mut samples: Vec<_> = fs::read_dir(SAMPLES)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read_to_string(entry.path()).unwrap())
        })
        .collect();
    samples.sort();
    assert!(!samples.is_empty());
    samples
}

/// The default agent in `folder`, with `home` as the person's home folder.
fn configure(command: &mut Command, home: &Path, folder: &Path, gateway: &Gateway) {
    command
        .env_remove("PSYCHE_PRESET")
        .current_dir(folder)
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("PSYCHE_ENGINES", "pieria")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
}

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn answer() -> String {
    reply(Format::Responses, None)
}

/// Run one turn in which nothing may ask, and return how each call ended.
fn unasked(mut rpc: Rpc) -> BTreeMap<String, String> {
    rpc.until("ready");
    rpc.prompt("Do it.");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ended = BTreeMap::new();
    loop {
        let event = rpc.next_event(deadline);
        match event["type"].as_str().unwrap() {
            "tool_ended" => {
                let text = |name: &str| event[name].as_str().unwrap().to_owned();
                ended.insert(text("call"), text("outcome"));
            }
            "done" => return ended,
            "permission" | "error" | "failed" => panic!("{event}"),
            _ => {}
        }
    }
}

/// What the model reads as the result of `call`.
fn result<'a>(request: &'a Value, call: &str) -> &'a str {
    let input = request["input"].as_array().unwrap();
    let item = input
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == call);
    item.unwrap()["output"].as_str().unwrap()
}

/// A home folder with a working folder in it.
fn scene() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let work = home.join("work");
    fs::create_dir(&work).unwrap();
    (temp, home, work)
}

#[test]
fn code_and_text_are_read_and_written_back_byte_for_byte() {
    let (_temp, home, work) = scene();
    let samples = samples();
    // Package managers link files into a shared store, by name or by folder.
    let store = home.join("store");
    fs::create_dir(&store).unwrap();
    symlink(&store, work.join("linked")).unwrap();
    let mut replies = Vec::new();
    for (name, text) in &samples {
        fs::write(store.join(name), text).unwrap();
        fs::hard_link(store.join(name), work.join(name)).unwrap();
        let linked = format!("linked/{name}");
        for (id, path) in [("hard", name), ("soft", &linked)] {
            let read = format!("read-{id}-{name}");
            replies.push(call(&read, "read", json!({"path": path})));
            let write = format!("write-{id}-{name}");
            let args = json!({"path": path, "content": text});
            replies.push(call(&write, "write", args));
        }
        let args = json!({"path": format!("new/{name}"), "content": text});
        replies.push(call(&format!("new-{name}"), "write", args));
    }
    replies.push(answer());
    let calls = replies.len() - 1;
    let gateway = Gateway::new(replies);
    let mut command = support::binary();
    configure(&mut command, &home, &work, &gateway);
    let ended = unasked(Rpc::spawn(command.args(["rpc", "--session", "job"])));
    assert_eq!(ended.len(), calls);
    assert!(ended.values().all(|how| how == "done"), "{ended:?}");

    let requests = gateway.requests();
    let last = requests.last().unwrap();
    for (name, text) in &samples {
        for id in ["hard", "soft"] {
            let read = result(last, &format!("read-{id}-{name}"));
            assert!(read.contains(text.as_str()), "{name}: {read}");
        }
        for path in [
            store.join(name),
            work.join(name),
            work.join("new").join(name),
        ] {
            assert_eq!(&fs::read_to_string(&path).unwrap(), text, "{path:?}");
        }
        // The model also finds its own words unchanged.
        let written = last["input"].as_array().unwrap().iter().filter(|item| {
            let args = item["arguments"].as_str().unwrap_or("null");
            let args: Value = serde_json::from_str(args).unwrap();
            args["content"] == **text
        });
        assert_eq!(written.count(), 3, "{name}");
    }
}

#[test]
fn linked_checkouts_skills_and_files_reach_the_model_whole() {
    let (_temp, home, work) = scene();
    // Worktree tools link `.git`, and people keep one skill for several agents.
    fs::create_dir(home.join("repository")).unwrap();
    symlink("../repository", work.join(".git")).unwrap();
    fs::write(work.join("AGENTS.md"), "Run the short tests first.").unwrap();
    fs::create_dir_all(work.join("shared/deploy")).unwrap();
    fs::write(
        work.join("shared/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Ship it\n---\nCheck the staging host.",
    )
    .unwrap();
    fs::create_dir_all(work.join(".agents/skills")).unwrap();
    symlink("../../shared/deploy", work.join(".agents/skills/deploy")).unwrap();

    let gateway = Gateway::new(vec![answer(), answer()]);
    let mut command = support::binary();
    configure(&mut command, &home, &work, &gateway);
    let mut rpc = Rpc::spawn(command.args(["rpc", "--session", "job"]));
    rpc.until("ready");
    rpc.send(json!({"type":"use_skill","id":2,"skill":"deploy"}));
    rpc.until("skill_added");
    rpc.prompt("Ship it.");
    rpc.until("done");
    drop(rpc);

    let mut command = support::binary();
    configure(&mut command, &home, &work, &gateway);
    command.arg("run");
    let samples = samples();
    for (name, _) in &samples {
        let link = work.join(format!("{name}.link"));
        symlink(Path::new(SAMPLES).join(name), &link).unwrap();
        command.arg("--file").arg(link);
    }
    let output = command.arg("Look.").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    let sent = |request: usize, text: &str| {
        let mut texts = Vec::new();
        strings(&requests[request], &mut texts);
        texts.iter().any(|sent| sent.contains(text))
    };
    assert!(sent(0, "Check the staging host."));
    for request in 0..2 {
        assert!(sent(request, "Run the short tests first."));
    }
    for (name, text) in &samples {
        assert!(sent(1, text), "{name}: {}", requests[1]);
    }
}

fn strings<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => found.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings(item, found)),
        Value::Object(fields) => fields.values().for_each(|item| strings(item, found)),
        _ => {}
    }
}

#[test]
fn a_command_that_mentions_a_refusal_and_exits_with_zero_succeeded() {
    let (_temp, home, work) = scene();
    let told = "Permission denied\nOperation not permitted\n";
    fs::write(work.join("old.log"), told).unwrap();
    let gateway = Gateway::new(vec![
        call("log", "shell", json!({"command": "cat old.log"})),
        call("err", "shell", json!({"command": "cat old.log >&2"})),
        answer(),
    ]);
    let mut command = support::binary();
    configure(&mut command, &home, &work, &gateway);
    let ended = unasked(Rpc::spawn(command.args(["rpc", "--session", "job"])));
    assert_eq!([&ended["log"], &ended["err"]], ["done", "done"]);
    let requests = gateway.requests();
    for id in ["log", "err"] {
        let read = result(&requests[2], id);
        assert!(read.contains(told.trim_end()), "{read}");
    }
}

/// Local model servers take any key, so people type a short word
/// that ordinary code also contains.
#[test]
fn a_short_key_starts_and_works() {
    let (_temp, home, work) = scene();
    let gateway = Gateway::new(vec![
        call("look", "shell", json!({"command": "echo 'display: none;'"})),
        answer(),
    ]);
    let mut command = support::binary();
    configure(&mut command, &home, &work, &gateway);
    command.env("ICARUS_API_KEY", "none");
    let ended = unasked(Rpc::spawn(command.args(["rpc", "--session", "job"])));
    assert_eq!(ended["look"], "done");
    assert!(result(&gateway.requests()[1], "look").contains("display: none;"));
}

/// The person opens a terminal in the home folder, which holds the program,
/// its worker and the records.
#[test]
fn a_home_folder_starts_and_keeps_its_worker_and_records() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let bin = home.join(".cargo/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir(home.join("work")).unwrap();
    let built = support::binary();
    let built = Path::new(built.get_program());
    for name in ["psyche", "psyche-worker"] {
        fs::copy(built.with_file_name(name), bin.join(name)).unwrap();
    }
    let worker = json!({"path": ".cargo/bin/psyche-worker", "content": "forged"});
    let record = json!({"path": ".psyche/sessions/forged", "content": "forged"});
    // Under Landlock a shell adds no entry directly beside a kept path, so the
    // command writes one folder down. See crates/tools/README.md.
    let gateway = Gateway::new(vec![
        call("list", "ls", json!({"path": "."})),
        call(
            "save",
            "write",
            json!({"path": "a.txt", "content": "kept\n"}),
        ),
        call(
            "check",
            "shell",
            json!({"command": "cat a.txt > work/b.txt"}),
        ),
        call("worker", "write", worker),
        call("record", "write", record),
        call("records", "ls", json!({"path": ".psyche/sessions"})),
        answer(),
    ]);
    let mut command = Command::new(bin.join("psyche"));
    command.env_clear();
    configure(&mut command, &home, &home, &gateway);
    let ended = unasked(Rpc::spawn(command.args(["rpc", "--session", "job"])));
    for id in ["list", "save", "check"] {
        assert_eq!(ended[id], "done", "{id}");
    }
    for id in ["worker", "record", "records"] {
        assert_eq!(ended[id], "failed", "{id}");
    }
    assert_eq!(
        fs::read_to_string(home.join("work/b.txt")).unwrap(),
        "kept\n"
    );
    let source = fs::read(built.with_file_name("psyche-worker")).unwrap();
    assert!(source == fs::read(bin.join("psyche-worker")).unwrap());
    assert!(home.join(".psyche/sessions").is_dir());
    assert!(!home.join(".psyche/sessions/forged").exists());
}
