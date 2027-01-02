// SPDX-License-Identifier: AGPL-3.0-only
//! A finished child that `delegate` continues, as the provider sees it.
use super::files::{FORMATS, KEY, answer, binary, call, catalog};
use crate::support::Gateway;
use psys_types::Format;
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
};

/// It moves to the end of each request. The provider leaves it out of the prefix.
const MARK: &str = r#","cache_control":{"type":"ephemeral"}"#;

/// The bytes of a request up to the end of its last conversation item.
fn conversation(body: &str, format: Format) -> &str {
    let field = match format {
        Format::Messages => r#""messages":["#,
        Format::Responses => r#""input":["#,
    };
    let start = body.find(field).unwrap() + field.len();
    let (mut depth, mut quoted, mut escaped) = (0, false, false);
    for (at, byte) in body.bytes().enumerate().skip(start) {
        if quoted {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => quoted = false,
                _ => (),
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'[' | b'{' => depth += 1,
            b']' if depth == 0 => return &body[..at],
            b']' | b'}' => depth -= 1,
            _ => (),
        }
    }
    panic!("the conversation has no end");
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> &'a str {
    let rest = text.split_once(open).unwrap().1;
    rest.split_once(close).unwrap().0
}

#[test]
fn a_continued_child_sends_its_first_run_again_byte_for_byte_and_remembers() {
    for format in FORMATS {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("note"), "The lantern is cobalt.").unwrap();
        let children = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = children.clone();
        let mut parents = 0;
        let gateway = Gateway::routed(7, move |bytes| {
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            let body: Value = serde_json::from_str(&text).unwrap();
            if catalog(&body) == ["read"] {
                let mut seen = seen.lock().unwrap();
                seen.push(text.replace(MARK, ""));
                // Only what the request holds can answer the second task.
                let known = if text.contains("lantern is cobalt") {
                    "cobalt"
                } else {
                    "I do not know"
                };
                return Some(match seen.len() {
                    1 => call(format, "read", json!({"path":"note"})),
                    2 => answer(format, "I read the note."),
                    _ => answer(format, &format!("Its color is {known}.")),
                });
            }
            parents += 1;
            Some(match parents {
                1 => call(
                    format,
                    "delegate",
                    json!({"name":"reader","task":"Read the note","tools":["read"]}),
                ),
                3 => {
                    let child = between(&text, "[child session: ", "]");
                    call(
                        format,
                        "delegate",
                        json!({"name":"reader","task":"Which color was it?","resume":child}),
                    )
                }
                _ => answer(format, "parent-finished"),
            })
        });
        // The second process has only the journals to go by.
        for text in ["Look at the note", "Ask the same helper again"] {
            let output = binary()
                .current_dir(&work)
                .env("PSYCHE_HOME", root.path().join("home"))
                .env("ICARUS_BASE_URL", gateway.base_url())
                .env("ICARUS_API_KEY", KEY)
                .env("PSYCHE_FORMAT", format.name())
                .args(["run", "--model", "fixture", "--session", "parent"])
                .args(["--engines", "none", "--allow", "all", text])
                .output()
                .unwrap();
            assert!(output.status.success(), "{format:?} {output:?}");
        }

        let children = children.lock().unwrap();
        assert_eq!(children.len(), 3, "{format:?}");
        // Instructions, tools and every earlier message, up to the last byte.
        for (earlier, later) in [(0, 1), (0, 2), (1, 2)] {
            let kept = conversation(&children[earlier], format);
            let sent = conversation(&children[later], format);
            assert!(kept.len() > 100 && kept.len() < sent.len());
            assert_eq!(kept.as_bytes(), &sent.as_bytes()[..kept.len()]);
            assert!(sent[kept.len()..].starts_with(",{"));
        }
        let first = conversation(&children[1], format);
        let added = &conversation(&children[2], format)[first.len()..];
        assert!(added.contains("I read the note.") && added.contains("Which color was it?"));
        assert!(!added.contains("lantern"));

        let last = gateway.requests().last().unwrap().to_string();
        assert!(last.contains("Its color is cobalt."), "{format:?} {last}");
        let db = psys_session_journal::Sessions::at(root.path().join("home/sessions"));
        let owner = psys_types::Owner::new("psyche", "local", "core").unwrap();
        assert_eq!(db.list(&owner).unwrap().len(), 2);
    }
}

/// A child of an earlier release holds every tool of its mode but `look_back`.
#[test]
fn a_child_from_before_workers_could_look_back_goes_on_in_its_mode() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let format = Format::Responses;
    let old = ["find", "grep", "ls", "read", "web_fetch", "web_search"];
    let mut asked = 0;
    let gateway = Gateway::routed(6, move |bytes| {
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        asked += 1;
        let task = match asked {
            1 => json!({"name":"reader","task":"Look.","tools":old}),
            4 => json!({"name":"reader","task":"Look again.","mode":"read_only",
                "resume":between(&text, "[child session: ", "]")}),
            _ => return Some(answer(format, "Done.")),
        };
        Some(call(format, "delegate", task))
    });
    for text in ["Look at it", "Ask the same helper again"] {
        let output = binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path().join("home"))
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", KEY)
            .env("PSYCHE_FORMAT", format.name())
            .args(["run", "--model", "fixture", "--session", "parent"])
            .args(["--engines", "none", "--allow", "all", text])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let requests = gateway.requests();
    assert_eq!(catalog(&requests[1]), old);
    assert_eq!(catalog(&requests[4]), old);
    assert!(requests[4].to_string().contains("Look again."));
}
