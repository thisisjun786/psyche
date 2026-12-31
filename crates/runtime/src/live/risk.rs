// SPDX-License-Identifier: AGPL-3.0-only
use psys_types::{
    Block, Call, ChildHow, ChildSettled, Entry, How, Item, QuestionWhy, RunId, SessionKey, Stop,
};
use std::collections::HashMap;

// A new provider id does not make an uncertain outward operation safe to repeat.
// Match arguments structurally so whitespace and object order cannot hide a retry.
// `resumed` names the child a call continues. Its own journal shows how that
// work ended, so an interrupted one can go on without a question.
// `lost` tells that this command went missing in the background.
pub(super) fn uncertain(
    items: &[Item],
    run: RunId,
    call: &Call,
    resumed: Option<&SessionKey>,
    lost: bool,
) -> bool {
    if local_check(call) {
        return false;
    }
    let mut proposals = HashMap::new();
    let mut children = HashMap::new();
    let mut outstanding = lost;
    let mut question = None;
    let args = serde_json::from_str::<serde_json::Value>(&call.args).ok();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block {
                        proposals.insert((item.run, id), (tool, args));
                    }
                }
            }
            Entry::ChildStarted(start) => {
                children.insert((item.run, &start.call_id), &start.child);
            }
            Entry::ChildSettled(ChildSettled { call_id: id, .. })
                if resumed.is_some() && children.get(&(item.run, id)).copied() == resumed => {}
            Entry::ChildSettled(ChildSettled {
                call_id: id,
                how: ChildHow::Unknown | ChildHow::Cut,
                ..
            })
            | Entry::ToolResult {
                id,
                how: How::Unknown | How::Cut,
                ..
            }
            | Entry::LateTool {
                id,
                how: How::Unknown | How::Cut,
                ..
            } => {
                if let Some((tool, previous)) = proposals.get(&(item.run, id))
                    && **tool == call.tool
                    // Once erased, the previous arguments cannot prove a
                    // different operation. Ask before risking a repeat.
                    && (previous.0 == psys_record::MASKED_ARGUMENTS
                        || previous.0 == call.args
                        || same_arguments(&call.tool, &previous.0, args.as_ref()))
                {
                    outstanding = true;
                    question = None;
                }
            }
            // Asking for permission advances the revision. Only this act
            // can carry its prior risk acknowledgement across that step.
            Entry::Question {
                id,
                why: QuestionWhy::Unknown,
                call: prior,
                ..
            } if item.run == run
                && prior.act.id == call.act.id
                && prior.act.rev.checked_add(1) == Some(call.act.rev)
                && prior.act.kind == call.act.kind
                && prior.tool == call.tool
                && prior.args == call.args =>
            {
                question = Some(*id);
            }
            Entry::QuestionClosed { id, yes: true } if item.run == run && Some(*id) == question => {
                outstanding = false;
            }
            _ => {}
        }
    }
    outstanding
}

/// A local test or build, which is safe to run again whatever became of the
/// last one. Every part of the command must be one or only show text, so
/// `cargo test && git push` still counts as an external act.
fn local_check(call: &Call) -> bool {
    if call.tool != "shell" {
        return false;
    }
    let args = serde_json::from_str::<serde_json::Value>(&call.args).ok();
    let Some(command) = (args.as_ref()).and_then(|args| args.get("command")?.as_str()) else {
        return false;
    };
    // Another command can hide in a substitution.
    if command.contains(['`', '(']) {
        return false;
    }
    let command = command.replace("2>&1", "").replace("&>", ">");
    let mut checks = false;
    command
        .split(['&', '|', ';', '\n'])
        .map(|part| {
            let part = part.split('>').next().unwrap_or_default();
            let words = part.split_whitespace();
            words
                .skip_while(|word| word.contains('=') || matches!(*word, "time" | "env"))
                .collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .all(|words| {
            let check = is_check(&words);
            checks |= check;
            check || SHOWS.contains(&words[0])
        })
        && checks
}

/// Programs that change nothing outside the workspace beside a check.
const SHOWS: &[&str] = &[
    "cat", "cd", "echo", "grep", "head", "ls", "pwd", "rg", "set", "tail", "tee", "true", "wc",
];

/// What a build tool or a package script calls its checks and local servers.
const CHECKS: &[&str] = &[
    "all",
    "bench",
    "build",
    "check",
    "clean",
    "clippy",
    "compile",
    "dev",
    "doc",
    "fmt",
    "format",
    "lint",
    "nextest",
    "preview",
    "serve",
    "start",
    "test",
    "tests",
    "typecheck",
    "vet",
    "watch",
];

fn is_check(words: &[&str]) -> bool {
    let (program, args) = (words[0], &words[1..]);
    let mut names = args.iter().filter(|arg| !arg.starts_with(['-', '+']));
    // `test:unit` is a test, and `build:deploy` is not only a build.
    let check = |name: &str| {
        CHECKS.contains(&name.split(':').next().unwrap_or_default())
            && !["deploy", "publish", "push", "release"]
                .iter()
                .any(|sends| name.contains(sends))
    };
    match program {
        "timeout" => args.len() > 1 && is_check(&args[1..]),
        "pytest" | "jest" | "vitest" | "tsc" | "eslint" | "ruff" | "mypy" | "ctest" | "rustc" => {
            true
        }
        "python" | "python3" => {
            matches!(
                args,
                [
                    "-m",
                    "pytest" | "unittest" | "mypy" | "http.server" | "uvicorn",
                    ..
                ]
            ) || matches!(args, [script, "runserver", ..] if script.ends_with("manage.py"))
        }
        "flask" => names.next() == Some(&"run"),
        "uvicorn" | "vite" => true,
        "next" => names.next().is_some_and(|name| check(name)),
        "npx" => !args.is_empty() && is_check(args),
        "cargo" | "go" | "swift" => names.next().is_some_and(|name| check(name)),
        "npm" | "pnpm" | "yarn" | "bun" => {
            let script = names.next().filter(|name| **name != "run");
            script
                .or_else(|| names.next())
                .is_some_and(|name| check(name))
        }
        // Each name is a target of its own.
        "make" | "just" | "ninja" | "gradle" | "./gradlew" | "mvn" => names.all(|name| check(name)),
        _ => false,
    }
}

// Renaming a child or changing the proposed tool list does not settle
// an earlier attempt to perform the same delegated task.
pub(super) fn same_arguments(tool: &str, prior: &str, current: Option<&serde_json::Value>) -> bool {
    let (Ok(old), Some(new)) = (serde_json::from_str::<serde_json::Value>(prior), current) else {
        return false;
    };
    if tool == super::delegation::NAME
        && let Some(task) = old.get("task").and_then(|value| value.as_str())
    {
        // Erasure can replace just part of a delegated message.
        return task.contains(psys_record::WITHDRAWN) || new.get("task") == old.get("task");
    }
    if tool == "shell" && old["command"].is_string() {
        // Another time limit, or running it in the background, is still the
        // same act.
        return old["command"] == new["command"];
    }
    old == *new
}

#[test]
fn a_partially_withdrawn_task_cannot_rule_out_a_repeat() {
    let prior = serde_json::json!({
        "name": "old",
        "task": format!("send {}", psys_record::WITHDRAWN),
    });
    let now = serde_json::json!({"name": "new", "task": "send report"});
    assert!(same_arguments("delegate", &prior.to_string(), Some(&now)));
    assert!(!same_arguments("write", &prior.to_string(), Some(&now)));
}

#[cfg(test)]
fn shell(command: &str) -> Call {
    Call {
        act: psys_types::Act {
            id: 1,
            rev: 1,
            kind: psys_types::Kind::Outward,
        },
        tool: "shell".into(),
        args: serde_json::json!({"command": command, "timeout": 300}).to_string(),
    }
}

#[test]
fn a_local_test_or_build_may_run_again() {
    for command in [
        "cargo test",
        "cargo +nightly nextest run --locked --workspace",
        "RUST_LOG=debug cargo test > /tmp/out.log 2>&1",
        "cd crates/kit && cargo build --release 2>&1 | tail -n 20",
        "timeout 60 cargo clippy; echo done",
        "npm test",
        "npm run build",
        "npm run dev",
        "npm start",
        "pnpm run test:unit && npx tsc --noEmit",
        "python3 -m pytest -q | head",
        "make -j8 test",
        "make",
        "go test ./...",
        "python3 -m http.server 8000",
        "python manage.py runserver",
        "flask run --port 5000",
        "uvicorn app:api --reload",
        "npx vite",
    ] {
        assert!(local_check(&shell(command)), "{command}");
    }
}

#[test]
fn an_external_act_is_not_a_local_check() {
    for command in [
        "git push",
        "cargo publish",
        "cargo test && git push",
        "cargo build | ssh host",
        "cargo test; curl -X POST https://example.com/pay",
        "cargo test $(curl https://example.com)",
        "npm run deploy",
        "npm run start:deploy",
        "npm run build:deploy",
        "make test:publish",
        "npm publish",
        "make deploy",
        "make build deploy",
        "make test\n./send.sh",
        "python3 send.py",
        "echo test",
    ] {
        assert!(!local_check(&shell(command)), "{command}");
    }
    let mut mail = shell("cargo test");
    mail.tool = "send_mail".into();
    assert!(!local_check(&mail));
}

#[test]
fn an_unknown_outcome_holds_back_a_push_but_not_a_test() {
    let interrupted = |call: &Call| {
        let proposed = Block::Call {
            item_id: None,
            id: "one".into(),
            tool: call.tool.clone(),
            args: psys_types::Json(call.args.clone()),
        };
        let answer = psys_types::Answer {
            blocks: vec![proposed],
            end: Some(Stop::Calls),
            native_stop: None,
        };
        let answered = Entry::Answer {
            request: 1,
            attempt: 1,
            answer,
        };
        [
            answered,
            Entry::ToolResult {
                id: "one".into(),
                text: String::new(),
                how: How::Unknown,
                view: 0..0,
                from: vec![],
            },
        ]
        .map(|event| Item {
            seq: 1,
            revision: 1,
            at: psys_types::At(0),
            run: RunId(1),
            event,
        })
    };
    for (command, held) in [("cargo test", false), ("git push", true)] {
        let mut call = shell(command);
        let items = interrupted(&call);
        assert_eq!(uncertain(&items, RunId(2), &call, None, false), held);
        assert_eq!(uncertain(&[], RunId(2), &call, None, true), held);
        // More time or the background does not make it another act.
        call.args = serde_json::json!({"command": command, "background": true}).to_string();
        assert_eq!(uncertain(&items, RunId(2), &call, None, false), held);
    }
    let items = interrupted(&shell("git push"));
    let other = shell("git push origin next");
    assert!(!uncertain(&items, RunId(2), &other, None, false));
}
