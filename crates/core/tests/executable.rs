// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::process::{Command, Output};

fn binary(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    command.env_clear().args(args);
    command
}

fn failure(output: Output, code: i32, cause: &str) {
    assert_eq!(output.status.code(), Some(code));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains(cause));
    assert!(!message.contains("private-marker"));
}

#[test]
fn local_commands_work_without_a_home_or_gateway() {
    for (flag, expected) in [
        ("--help", "psyche run"),
        ("--version", env!("CARGO_PKG_VERSION")),
    ] {
        let result = binary(&[flag]).output().unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
        assert!(String::from_utf8(result.stdout).unwrap().contains(expected));
    }
    failure(binary(&["run"]).output().unwrap(), 2, "run requires");
    for args in [
        &["sessions"][..],
        &["cache", "example"],
        &["fork", "source", "copy"],
    ] {
        failure(binary(args).output().unwrap(), 3, "PSYCHE_HOME");
    }
}

#[test]
fn opening_a_sensitive_session_reports_the_journal_reason_without_the_key() {
    let output = binary(&["rpc", "--session", "private-marker"])
        .env("ICARUS_BASE_URL", "https://example.invalid")
        .env("ICARUS_API_KEY", "private-marker")
        .env("PSYCHE_HOME", ".")
        .output()
        .unwrap();
    failure(output, 4, "sensitive session key");
}

#[test]
fn live_commands_require_both_settings_and_never_echo_values() {
    let endpoint = format!("{}://{}.invalid/v1", "https", "private-marker");
    for args in [
        &[][..],
        &["chat"],
        &["resume", "example"],
        &["rpc"],
        &["run", "--model", "opus", "private-marker"],
    ] {
        let mut cmd = binary(args);
        cmd.env("OTHER_BASE_URL", &endpoint)
            .env("OTHER_API_KEY", "private-marker");
        failure(cmd.output().unwrap(), 3, "ICARUS_BASE_URL");
        cmd.env("ICARUS_BASE_URL", &endpoint);
        failure(cmd.output().unwrap(), 3, "ICARUS_API_KEY");
        cmd.env("ICARUS_API_KEY", "private-marker");
        failure(cmd.output().unwrap(), 3, "PSYCHE_HOME");
    }
}
