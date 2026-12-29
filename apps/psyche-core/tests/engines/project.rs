// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The installed command with Cradle's project check, from the first words on.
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
fn a_selection_without_cradle_a_switch_and_a_world_each_leave_the_check_out() {
    if root_user() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = project(root);
    fs::write(work.join("notes.rs"), "pending").unwrap();
    let told = |session: &str, set: &dyn Fn(&mut Command)| sent(root, session, set).contains(MARK);

    // A look that takes too long is dropped, so a loaded machine may need another.
    let default = (0..3)
        .map(|n| format!("default-{n}"))
        .find(|session| told(session, &|_| {}))
        .expect("no check by default");
    assert!((0..3).any(|n| {
        told(&format!("named-{n}"), &|run| {
            run.args(["--engines", "cradle"]);
        })
    }));
    assert!(!told("without", &|run| {
        run.args(["--engines", "pieria,moirai"]);
    }));
    assert!(!told("none", &|run| {
        run.env("PSYCHE_ENGINES", "none");
    }));
    assert!(!told("off", &|run| {
        run.env("PSYCHE_PROJECT_CHECK", "off");
    }));
    // The same state is not told twice, not even after a restart.
    assert_eq!(sent(root, &default, |_| {}).matches(MARK).count(), 1);

    fs::write(
        root.join("cradle.json"),
        json!({"begin":0,"utc_offset_min":0,
            "cast":[{"id":"a","name":"Ari","character":"Gardener","voice":"plain",
                "home":"here","wakes":420,"sleeps":1380}],
            "places":[{"id":"here","name":"Garden"}]})
        .to_string(),
    )
    .unwrap();
    assert!(!told("world", &|run| {
        run.args(["--engines", "cradle"])
            .env("PSYCHE_PROJECT_CHECK", "on");
    }));
}
