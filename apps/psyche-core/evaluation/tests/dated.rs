// SPDX-License-Identifier: AGPL-3.0-only
//! The evaluation asks Psyche Core through its own binary.
use psys_mock_gateway::{MockGateway, Reply};
use std::process::{Command, Output};

const JUNE_29: &str = "1751155200000";

fn ask(gateway: &MockGateway, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_memory-eval"))
        .args(args)
        .current_dir(home.path())
        .env_clear()
        .env("PSYCHE_HOME", home.path())
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "test")
        .output()
        .unwrap()
}

#[test]
fn a_dated_question_is_answered_by_psyche_core() {
    let gateway = MockGateway::answering(|_| Reply::Stream(vec!["Ada".into()], None));
    let run = ["--evaluation-at-ms", JUNE_29, "run", "--model", "mock"];
    let output = ask(
        &gateway,
        &[&run[..], &["--engines", "none", "Who hosts?"]].concat(),
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "Ada");
}

#[test]
fn a_wrong_time_or_command_never_reaches_the_model() {
    let gateway = MockGateway::answering(|_| panic!("nothing may be asked"));
    for (args, cause) in [
        (&["--evaluation-at-ms"][..], "name the evaluation time"),
        (&["--evaluation-at-ms", "June", "run", "x"], "invalid"),
        (&["--evaluation-at-ms", JUNE_29, "sessions"], "only run"),
    ] {
        let output = ask(&gateway, args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(cause));
    }
}
