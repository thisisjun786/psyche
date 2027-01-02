// SPDX-License-Identifier: AGPL-3.0-only
//! The installed command in two folders, with nothing configured but a model.
use super::*;

const HABIT: &str = "I prefer terse summaries";
const FACT: &str = "The billing queue listens on port 4711";

fn start(root: &Path, folder: &str, gateway: &Gateway, session: &str) -> Command {
    let work = root.join(folder);
    std::fs::create_dir_all(&work).unwrap();
    let mut command = run(root, gateway, session);
    command.current_dir(work);
    command
}

fn ask(root: &Path, folder: &str, session: &str) -> String {
    let gateway = Gateway::new(vec![answer()]);
    let mut command = start(root, folder, &gateway, session);
    finish(
        &mut command,
        "Which summaries, and which billing queue port?",
    );
    gateway.requests()[0]["input"].to_string()
}

fn save(root: &Path, session: &str, words: &str, scope: &str) {
    let call = response(
        json!({"type":"function_call","call_id":"save","name":"remember",
        "arguments":json!({"quote":words,"scope":scope}).to_string()}),
    );
    let gateway = Gateway::new(vec![call, answer()]);
    let mut command = start(root, "project_alpha", &gateway, session);
    finish(
        command.args(["--allow", "remember"]),
        &format!("Remember this. {words}."),
    );
}

#[test]
fn folders_share_the_person_and_not_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    save(root, "habit", HABIT, "personal");
    save(root, "fact", FACT, "project");

    let there = ask(root, "project_beta", "beta");
    assert!(there.contains(HABIT), "{there}");
    assert!(!there.contains("4711"), "{there}");
    let here = ask(root, "project_alpha", "alpha");
    assert!(here.contains(HABIT) && here.contains("4711"), "{here}");

    // Reopened from another folder, a session keeps the one it began in.
    let gateway = Gateway::new(vec![answer()]);
    let mut command = start(root, "project_alpha", &gateway, "beta");
    finish(&mut command, "Which billing queue port again?");
    let reopened = gateway.requests()[0]["input"].to_string();
    assert!(!reopened.contains("4711"), "{reopened}");

    for (session, words) in [("habit", HABIT), ("fact", FACT)] {
        let number = support::said(root, words).unwrap();
        let gateway = Gateway::new(vec![]);
        let output = start(root, "project_beta", &gateway, session)
            .arg(format!("Forget message {number}."))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    for (folder, session) in [("project_alpha", "alpha-2"), ("project_beta", "beta-2")] {
        let after = ask(root, folder, session);
        assert!(!after.contains(HABIT) && !after.contains("4711"), "{after}");
    }
}
