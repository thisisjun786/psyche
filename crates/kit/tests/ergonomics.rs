// SPDX-License-Identifier: AGPL-3.0-only
//! The shell samples of `contracts/ergonomics` at the gate of a coding session:
//! everyday commands never ask, and wiping the computer or the home folder does.
use psys_kit::boundary::Workspace;
use psys_kit::hands::{PlanMode, classify, live_gate};
use psys_permission::{Answer, Decision, Gate};
use psys_types::{Act, Call, Owner, RunId, SessionKey};
use std::path::Path;

const SAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/ergonomics");
const RUN: RunId = RunId(1);

fn commands(file: &str) -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(SAMPLES).join(file)).unwrap();
    let commands: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    assert!(!commands.is_empty(), "{file}");
    commands
}

fn shell(command: &str) -> Call {
    let act = Act {
        id: 1,
        rev: 1,
        kind: classify("shell"),
    };
    Call {
        act,
        tool: "shell".into(),
        args: serde_json::json!({"command": command}).to_string(),
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: name.into(),
    }
}

/// The gate of a coding session named `parent`, working in `folder`.
fn coding(folder: &Path) -> Gate {
    let workspace = Workspace::at(folder).unwrap();
    live_gate(
        key("parent"),
        vec![],
        PlanMode::default(),
        None,
        Some(workspace),
    )
}

#[test]
fn everyday_commands_run_without_a_question() {
    let folder = tempfile::tempdir().unwrap();
    let gate = coding(folder.path());
    let (parent, child) = (key("parent"), key("child"));
    let mut stopped = Vec::new();
    for command in commands("everyday.txt") {
        let own = gate.decide(&parent, RUN, shell(&command), None);
        // A child cannot ask, so a question would end its call.
        let childs = gate.decide_child(&parent, &child, RUN, shell(&command));
        if !matches!((own, childs), (Decision::Allowed(_), Decision::Allowed(_))) {
            stopped.push(command);
        }
    }
    assert!(stopped.is_empty(), "stopped ordinary work: {stopped:#?}");
}

#[test]
fn a_wipe_waits_for_the_answer_to_that_call() {
    let folder = tempfile::tempdir().unwrap();
    let gate = coding(folder.path());
    let (parent, child) = (key("parent"), key("child"));
    for command in commands("wipes.txt") {
        let call = shell(&command);
        let asked = gate.decide(&parent, RUN, call.clone(), None);
        assert!(matches!(asked, Decision::Ask), "{command}");
        let childs = gate.decide_child(&parent, &child, RUN, call.clone());
        assert!(!matches!(childs, Decision::Allowed(_)), "{command}");
        let yes = Answer::new(&parent, RUN, &call);
        let answered = gate.decide(&parent, RUN, call, Some(&yes));
        assert!(matches!(answered, Decision::Allowed(_)), "{command}");
    }
}
