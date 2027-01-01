// SPDX-License-Identifier: AGPL-3.0-only
//! Real programs on a real process group.
use psys_connector_runner::{Connector, Error, Failure, Limits, Reply};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn shell(script: &str) -> Connector {
    Connector::new("/bin/sh")
        .unwrap()
        .args(["-c", script])
        .limits(Limits {
            time: Duration::from_secs(20),
            bytes: 4096,
        })
}

async fn run(connector: &Connector) -> Result<Reply, Error> {
    let folder = tempfile::tempdir().unwrap();
    connector.call("read", &json!({}), folder.path()).await
}

const DONE: &str = r#"echo '{"v":1,"done":{}}'"#;

#[tokio::test]
async fn a_call_hands_over_its_request_and_returns_the_items_in_order() {
    let script = r#"read -r line
        printf '{"v":1,"item":%s}\n' "$line"
        echo '{"v":1,"item":2}'
        echo '{"v":1,"done":{"cursor":"7"}}'
        echo 'noise after the result'"#;
    let folder = tempfile::tempdir().unwrap();
    let input = json!({"cursor": null, "room": "한글 \n 방"});
    let reply = shell(script).call("read", &input, folder.path()).await;
    let request = json!({"v": 1, "call": "read", "input": input});
    assert_eq!(
        reply,
        Ok(Reply {
            items: vec![request, json!(2)],
            done: json!({"cursor": "7"}),
        })
    );
}

#[tokio::test]
async fn null_is_an_item_and_a_result_like_any_other() {
    let script = r#"echo '{"v":1,"item":null}'
        echo '{"v":1,"done":null}'"#;
    let reply = run(&shell(script)).await.unwrap();
    assert_eq!((reply.items, reply.done), (vec![Value::Null], Value::Null));
}

#[tokio::test]
async fn the_program_sees_only_the_variables_on_its_list() {
    // `env` is a program of its own, so the shell's variables show as well.
    let script = format!(
        r#"/usr/bin/env | while IFS='=' read -r name rest; do
            printf '{{"v":1,"item":"%s"}}\n' "$name"
        done; {DONE}"#
    );
    let names = |reply: Reply| -> Vec<String> {
        let own = ["PWD", "SHLVL", "_", "OLDPWD"];
        let names = reply.items.iter().filter_map(Value::as_str);
        names
            .filter(|n| !own.contains(n))
            .map(String::from)
            .collect()
    };
    assert!(std::env::var_os("PATH").is_some() && std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let none = run(&shell(&script)).await.unwrap();
    assert_eq!(names(none), Vec::<String>::new());
    let listed = shell(&script).pass_env(["CARGO_MANIFEST_DIR", "PSYCHE_NOT_SET_ANYWHERE"]);
    assert_eq!(names(run(&listed).await.unwrap()), ["CARGO_MANIFEST_DIR"]);
}

#[tokio::test]
async fn standard_error_goes_nowhere_and_never_fills_up() {
    let script = format!("head -c 1000000 /dev/zero >&2; echo secret >&2; {DONE}");
    let connector = shell(&script).pass_env(["PATH"]);
    assert_eq!(run(&connector).await.unwrap().items, Vec::<Value>::new());
    let broken = shell("echo secret >&2; echo secret; exit 3");
    let error = run(&broken).await.unwrap_err();
    assert_eq!(error, Error::Protocol);
    assert!(!format!("{error} {error:?} {}", error.code()).contains("secret"));
}

async fn gone(pid: &Path) {
    let pid = std::fs::read_to_string(pid).unwrap();
    let pid = pid.trim().parse().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    let start = Instant::now();
    // Whoever inherits a killed process needs a moment to collect it.
    while rustix::process::test_kill_process(pid).is_ok() {
        assert!(start.elapsed() < Duration::from_secs(10), "still running");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_slow_program_ends_with_its_children() {
    let folder = tempfile::tempdir().unwrap();
    let limits = Limits {
        time: Duration::from_secs(1),
        bytes: 4096,
    };
    let slow = shell("sleep 600 & echo $! > child; wait")
        .pass_env(["PATH"])
        .limits(limits);
    let result = slow.call("read", &json!({}), folder.path()).await;
    assert_eq!(result, Err(Error::TimedOut));
    gone(&folder.path().join("child")).await;
}

#[tokio::test]
async fn a_finished_or_abandoned_call_leaves_no_child_behind() {
    let folder = tempfile::tempdir().unwrap();
    let pid = folder.path().join("child");
    let left = shell(&format!("sleep 600 & echo $! > child; {DONE}")).pass_env(["PATH"]);
    left.call("read", &json!({}), folder.path()).await.unwrap();
    gone(&pid).await;

    std::fs::remove_file(&pid).unwrap();
    let slow = shell("sleep 600 & echo $! > part; mv part child; wait").pass_env(["PATH"]);
    let input = json!({});
    tokio::select! {
        _ = slow.call("read", &input, folder.path()) => panic!("it ended by itself"),
        () = async {
            while !pid.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }
    gone(&pid).await;
}

#[tokio::test]
async fn too_much_output_ends_the_call_with_or_without_lines() {
    for script in [
        r#"while :; do echo '{"v":1,"item":1}'; done"#,
        "while :; do printf aaaaaaaaaaaaaaaa; done",
    ] {
        assert_eq!(run(&shell(script)).await, Err(Error::TooLarge));
    }
    let exact = DONE.len() - "echo ''".len() + 1;
    let limit = |bytes| {
        shell(DONE).limits(Limits {
            time: Duration::from_secs(20),
            bytes,
        })
    };
    assert!(run(&limit(exact as u64)).await.is_ok());
    assert_eq!(run(&limit(exact as u64 - 1)).await, Err(Error::TooLarge));
}

#[tokio::test]
async fn every_other_ending_has_a_fixed_code() {
    let item = r#"echo '{"v":1,"item":1}'; "#;
    for (script, code) in [
        (format!("{item}exit 0"), "ended"),
        (format!(r#"{item}printf '{{"v":1,"done":{{}}}}'"#), "ended"),
        ("echo".into(), "protocol"),
        ("echo hello".into(), "protocol"),
        (r#"echo '{"v":2,"done":{}}'"#.into(), "protocol"),
        (r#"echo '{"v":1}'"#.into(), "protocol"),
        (r#"echo '{"v":1,"item":1,"done":1}'"#.into(), "protocol"),
        (
            r#"echo '{"v":1,"error":"my token is x"}'"#.into(),
            "protocol",
        ),
        (r#"echo '{"v":1,"error":"sign_in"}'"#.into(), "sign_in"),
        (
            r#"echo '{"v":1,"error":"rate_limited"}'"#.into(),
            "rate_limited",
        ),
    ] {
        let error = run(&shell(&script)).await.unwrap_err();
        assert_eq!(error.code(), code, "{script}");
    }
    let reported = run(&shell(r#"echo '{"v":1,"error":"unavailable"}'"#)).await;
    assert_eq!(reported, Err(Error::Reported(Failure::Unavailable)));
}

#[tokio::test]
async fn only_the_program_at_the_named_path_runs() {
    for named in ["sh", "./sh", "bin/sh", ""] {
        assert_eq!(Connector::new(named).unwrap_err(), Error::Start);
    }
    let folder = tempfile::tempdir().unwrap();
    let missing = folder.path().join("connector");
    std::fs::write(folder.path().join("plain"), "not a program").unwrap();
    for program in [missing, folder.path().join("plain")] {
        let connector = Connector::new(program).unwrap();
        assert_eq!(run(&connector).await, Err(Error::Start));
    }
}

#[tokio::test]
async fn a_program_that_ignores_a_long_request_can_still_answer() {
    let folder = tempfile::tempdir().unwrap();
    let input = json!({"text": "a".repeat(1_000_000)});
    let reply = shell(DONE).call("read", &input, folder.path()).await;
    assert_eq!(reply.unwrap().done, json!({}));
}
