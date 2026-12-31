// SPDX-License-Identifier: AGPL-3.0-only
//! The installed command with its project check, from the first words on.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::Stdio,
};

const MARK: &str = "Project check of the working folder.";

fn git(folder: &Path, args: &[&str]) {
    let status = Command::new("git").args(args).current_dir(folder).status();
    assert!(status.unwrap().success(), "{args:?}");
}

fn project(root: &Path) -> std::path::PathBuf {
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    git(&work, &["init", "-q"]);
    work
}

/// The command leaves the check out for root, whom its process limit does not bind.
fn root_user() -> bool {
    rustix::process::geteuid().is_root()
}

/// What one command sent to the model.
fn sent(root: &Path, session: &str, set: impl FnOnce(&mut Command)) -> String {
    let gateway = Gateway::new(vec![answer()]);
    let mut command = run(root, &gateway, session);
    command.env("PATH", std::env::var_os("PATH").unwrap());
    set(&mut command);
    finish(&mut command, "Hello");
    let [request]: [Value; 1] = gateway.requests().try_into().unwrap();
    request["input"].to_string()
}

#[test]
fn a_coding_session_hears_of_the_project_only_when_it_changed() {
    if root_user() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = project(dir.path());
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let mut child = support::binary()
        .current_dir(&work)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", dir.path())
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["rpc", "--model", "fixture", "--session", "talk"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut until = |kind: &str| {
        loop {
            let event: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_ne!(event["type"], "error", "{event}");
            assert!(!event.to_string().contains(MARK), "the person saw {event}");
            if event["type"] == kind {
                break;
            }
        }
    };
    until("ready");
    for id in 1..=3 {
        if id == 3 {
            fs::write(work.join("notes.rs"), "by the person").unwrap();
        }
        writeln!(input, "{}", json!({"type":"prompt","id":id,"text":"Go on"})).unwrap();
        until("done");
        // The look that follows a turn must not see what this test does next.
        std::thread::sleep(std::time::Duration::from_millis(700));
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    let told: Vec<_> = gateway
        .requests()
        .iter()
        .map(|request| request["input"].to_string().matches(MARK).count())
        .collect();
    assert_eq!(told, [0, 0, 1]);
    let last = gateway.requests()[2]["input"].to_string();
    assert!(
        last.contains("Changed since your last turn (1): "),
        "{last}"
    );
    assert!(last.contains("notes.rs"));
}

#[test]
fn the_check_belongs_to_no_engine_and_only_its_own_switch_turns_it_off() {
    if root_user() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = project(root);
    fs::write(work.join("notes.rs"), "pending").unwrap();
    // A look that takes too long is dropped, so a loaded machine may need another.
    let told = |name: &str, set: &dyn Fn(&mut Command)| {
        let mut sessions = (0..3).map(|n| format!("{name}-{n}"));
        sessions.find(|session| sent(root, session, set).contains(MARK))
    };

    let default = told("default", &|_| {}).expect("no check by default");
    for engines in ["clotho", "cradle", "pieria,moirai", "none"] {
        let selected = |run: &mut Command| {
            run.env("PSYCHE_ENGINES", engines);
        };
        assert!(
            told(&engines.replace(',', "-"), &selected).is_some(),
            "{engines}"
        );
    }
    let off = |run: &mut Command| {
        run.env("PSYCHE_PROJECT_CHECK", "off");
    };
    assert_eq!(told("off", &off), None);
    // The same state is not told twice, not even after a restart.
    assert_eq!(sent(root, &default, |_| {}).matches(MARK).count(), 1);

    // A village beside it changes nothing. Real work and fiction do not share a place.
    fs::write(root.join("cradle.json"), village().to_string()).unwrap();
    let lived = |run: &mut Command| {
        run.args(["--engines", "clotho"]);
    };
    assert!(told("village", &lived).is_some());
}
