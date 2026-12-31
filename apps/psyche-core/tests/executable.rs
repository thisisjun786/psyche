// SPDX-License-Identifier: AGPL-3.0-only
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
fn a_command_explains_itself_before_it_needs_any_setting() {
    for (args, expected) in [
        (&["telegram", "--help"][..], "--allow-user"),
        (&["telegram", "-h"], "--idle-minutes"),
        (&["telegram", "--allow-user", "5", "--help"], "--base-url"),
        (&["run", "--help"], "psyche run"),
        (&["t3", "--help"], "psyche t3 acp"),
        (&["t3", "acp", "-h"], "psyche t3 acp"),
        (&["status", "--help"], "psyche start"),
        (&["backup", "--help"], "psyche backup"),
        (&["login", "--help"], "psyche login"),
        (&["key", "set", "--help"], "psyche key set"),
    ] {
        let result = binary(args).output().unwrap();
        assert_eq!(result.status.code(), Some(0), "{args:?} {result:?}");
        assert!(result.stderr.is_empty(), "{args:?}");
        assert!(String::from_utf8(result.stdout).unwrap().contains(expected));
    }
    failure(
        binary(&["private-marker", "--help"]).output().unwrap(),
        2,
        "unknown command",
    );
}

#[test]
fn the_package_name_starts_the_program_beside_it() {
    let short = env!("CARGO_BIN_EXE_psys");
    let run = |program: &std::path::Path, args: &[&str]| {
        Command::new(program)
            .env_clear()
            .args(args)
            .output()
            .unwrap()
    };
    let version = run(short.as_ref(), &["--version"]);
    assert_eq!(version, binary(&["--version"]).output().unwrap());
    let refused = run(short.as_ref(), &["run"]);
    assert_eq!(refused, binary(&["run"]).output().unwrap());
    failure(refused, 2, "run requires");

    let alone = tempfile::tempdir().unwrap();
    let copy = alone.path().join("psys");
    std::fs::copy(short, &copy).unwrap();
    failure(run(&copy, &["--version"]), 1, "cannot start the psyche");
}

#[test]
fn help_names_the_engines_and_explains_which_ones_are_selectable() {
    let output = binary(&["--help"]).output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for term in [
        "PIERIA",
        "MOIRAI",
        "GAIA",
        "Icarus",
        "Lachesis",
        "Atropos",
        "Clotho",
        "Mnemosyne",
        "Larnax",
        "RIYA",
        "Core Slot",
        "Outlet",
        "Plug",
    ] {
        assert!(help.contains(term), "missing {term}");
    }
    // The accepted values keep the old names, each beside the engine it selects.
    for value in ["pieria (Lachesis)", "moirai (Atropos)", "cradle (Clotho)"] {
        assert!(help.contains(value), "missing {value}");
    }
    for old in ["Pieria", "Moirai", "Cradle"] {
        assert!(!help.contains(old), "{old}");
    }
    assert!(!help.contains("Disable all engines"));
}

#[test]
fn a_session_may_be_named_after_a_configured_value() {
    let home = tempfile::tempdir().unwrap();
    let output = binary(&["rpc", "--session", "psyche-local"])
        .env("ICARUS_BASE_URL", "https://example.invalid")
        .env("ICARUS_API_KEY", "psyche-local")
        .env("PSYCHE_MODEL", "opus")
        .env("PSYCHE_HOME", home.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let ready = String::from_utf8(output.stdout).unwrap();
    assert!(ready.contains(r#""type":"ready""#), "{ready}");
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

fn refused_storage(setting: &str, existing: bool, code: i32, reason: &str) {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let file = sessions.join("engines.json");
    let legacy = include_bytes!("../../../crates/runtime/tests/legacy-seat.json");
    if existing {
        std::fs::write(&file, legacy).unwrap();
    }
    let output = binary(&["rpc", "--session", "fresh", "--model", "test"])
        .current_dir(home.path())
        .env("PSYCHE_HOME", home.path())
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", "https://example.invalid")
        .env("ICARUS_API_KEY", "fixture-only")
        .env("PSYCHE_SEAT_POSTGRES", setting)
        .output()
        .unwrap();
    let mut files = std::fs::read_dir(&sessions).unwrap();
    assert!(
        files.all(|entry| entry.unwrap().file_type().unwrap().is_file()),
        "created a session directory before checking engine storage"
    );
    if existing {
        assert_eq!(std::fs::read(file).unwrap(), legacy.as_slice());
    } else {
        assert!(!file.exists());
    }
    assert!(!sessions.join("engines.postgres").exists());
    failure(output, code, reason);
}

#[test]
fn storage_rejects_invalid_settings_before_creating_a_session() {
    for setting in ["", "private-marker"] {
        refused_storage(setting, false, 3, "PSYCHE_SEAT_POSTGRES");
    }
}

#[test]
fn storage_rejects_unreachable_server_before_creating_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("private-marker");
    refused_storage(
        &format!("host={}", socket.display()),
        false,
        4,
        "engine storage",
    );
}

#[test]
fn storage_rejects_engine_state_before_creating_a_session() {
    let dir = tempfile::tempdir().unwrap();
    refused_storage(
        &format!("host={}", dir.path().display()),
        true,
        4,
        "new sessions folder",
    );
}
