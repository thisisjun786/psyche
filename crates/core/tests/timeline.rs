// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::Duration,
};

/// No model or gateway is configured for any of these.
fn psyche(home: &Path, args: &[&str]) -> Output {
    on(None, home, args)
}

/// With a setting, engine storage is on that PostgreSQL server.
fn on(server: Option<&str>, home: &Path, args: &[&str]) -> Output {
    let mut command = support::binary();
    command.env("PSYCHE_HOME", home).args(args);
    command.envs(server.map(|setting| ("PSYCHE_SEAT_POSTGRES", setting)));
    command.output().unwrap()
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn rows(home: &Path) -> Vec<Vec<String>> {
    listed(psyche(home, &["timeline"]))
}

fn listed(output: Output) -> Vec<Vec<String>> {
    ok(output)
        .lines()
        .skip(1)
        .map(|line| line.split('\t').map(String::from).collect())
        .collect()
}

fn post_list_and_take_back(home: &Path, server: Option<&str>) {
    let psyche = |args: &[&str]| on(server, home, args);
    let rows = || listed(psyche(&["timeline"]));
    assert!(rows().is_empty());
    let number = ok(psyche(&["post", "등대에 불이\n들어왔다"]));
    let [row] = &rows()[..] else {
        panic!("one post")
    };
    assert_eq!(row[0], number.trim());
    assert_eq!(row[2..], ["you", "등대에 불이\\n들어왔다"]);
    for _ in 0..2 {
        let done = ok(psyche(&["post", "--withdraw", number.trim()]));
        assert_eq!(done, "taken off the timeline\n");
        assert!(rows().is_empty());
    }
    for missing in ["1", "99"] {
        let output = psyche(&["post", "--withdraw", missing]);
        assert_eq!(output.status.code(), Some(2));
        let reason = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(reason.contains("none of your posts"), "{reason}");
    }
    assert_eq!(ok(psyche(&["sessions"])).lines().count(), 1);
}

#[test]
fn posting_listing_and_taking_back_need_no_model() {
    let home = tempfile::tempdir().unwrap();
    post_list_and_take_back(home.path(), None);
}

#[test]
#[ignore = "requires an isolated local PostgreSQL test database"]
fn posts_use_the_engine_storage_of_the_folder() {
    let setting = ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", std::env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ");
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    post_list_and_take_back(home, Some(&setting));
    for args in [&["post", "Snow."][..], &["timeline"]] {
        let refused = psyche(home, args);
        assert_eq!(refused.status.code(), Some(3));
        let reason = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(reason.contains("set PSYCHE_SEAT_POSTGRES"), "{reason}");
    }
    assert!(home.join("sessions/engines.postgres").is_file());
    assert!(!home.join("sessions/engines.json").exists());
}

#[test]
fn posts_from_several_processes_beside_an_open_chat_are_all_kept() {
    let (dir, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let home = dir.path();
    let gateway = support::Gateway::new(vec![]);
    let mut chat = support::binary()
        .current_dir(work.path())
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args([
            "chat",
            "--model",
            "fixture",
            "--engines",
            "cradle",
            "--session",
            "open",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let output = BufReader::new(chat.stdout.take().unwrap());
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in output.lines() {
            let _ = tx.send(line.unwrap());
        }
    });
    let ready = lines.recv_timeout(Duration::from_secs(10));
    assert_eq!(ready.as_deref(), Ok("Session open ready"));

    let post = |text: &str| -> std::process::Child {
        let mut command: Command = support::binary();
        command.env("PSYCHE_HOME", home).args(["post", text]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    };
    let posting = ["one", "two", "three", "four"].map(post);
    let numbers = posting.map(|child| ok(child.wait_with_output().unwrap()));
    let mut kept: Vec<_> = rows(home).into_iter().map(|row| row[3].clone()).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["four", "one", "three", "two"]);
    ok(psyche(home, &["post", "--withdraw", numbers[0].trim()]));
    assert!(!rows(home).iter().any(|row| row[3] == "one"));
    assert!(chat.try_wait().unwrap().is_none(), "the chat ended early");
    writeln!(chat.stdin.take().unwrap(), "/close").unwrap();
    assert!(chat.wait().unwrap().success());
    assert!(gateway.requests().is_empty());
}
