// SPDX-License-Identifier: AGPL-3.0-only
//! Work comes out the same whether or not a village runs beside it.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use support::Gateway;

const HOUR: u64 = 3_600_000;

fn response(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

/// Two people whose day began `woke` hours ago and lasts `awake` hours.
fn village(woke: u64, awake: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let begin = (now - woke * HOUR) / 60_000 * 60_000;
    let minute = |at: u64| at / 60_000 % 1440;
    let person = |id: &str| {
        json!({"id":id,"name":id,"character":"Gardener","voice":"plain","home":"garden",
            "wakes":minute(begin),"sleeps":minute(begin + awake * HOUR)})
    };
    json!({"begin":begin,"utc_offset_min":0,"cast":[person("a"), person("b")],
        "places":[{"id":"garden","name":"Garden"}]})
    .to_string()
}

struct Worked {
    code: Option<i32>,
    said: String,
    warned: String,
    requests: Vec<Value>,
    file: Option<String>,
    seat: String,
}

fn work(engines: &str, cradle: Option<String>, allow: &[&str]) -> Worked {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("work")).unwrap();
    if let Some(text) = cradle {
        std::fs::create_dir(root.join("home")).unwrap();
        std::fs::write(root.join("home/cradle.json"), text).unwrap();
    }
    let replies = [
        response(
            json!({"type":"function_call","call_id":"note","name":"write",
            "arguments":json!({"path":"note.txt","content":"Water the pear tree."}).to_string()}),
        ),
        response(json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"DONE"}]})),
    ];
    // The village asks only once the work is done, and has to be refused then as well.
    let mut replies = replies.into_iter();
    let gateway = Gateway::routed(usize::MAX, move |_| replies.next());
    let output = support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["run", "--model", "fixture", "--session", "job"])
        .args(["--engines", engines, "--wait-engines"])
        .args(allow)
        .arg("Write the note.")
        .output()
        .unwrap();
    let plain = |text: String, root: &Path| text.replace(root.to_str().unwrap(), "ROOT");
    Worked {
        code: output.status.code(),
        said: String::from_utf8(output.stdout).unwrap(),
        warned: plain(String::from_utf8(output.stderr).unwrap(), &root),
        requests: gateway
            .requests()
            .iter()
            .map(|r| serde_json::from_str(&plain(r.to_string(), &root)).unwrap())
            .collect(),
        file: std::fs::read_to_string(root.join("work/note.txt")).ok(),
        seat: std::fs::read_to_string(root.join("home/sessions/engines.json")).unwrap_or_default(),
    }
}

#[test]
fn work_is_the_same_with_and_without_a_village() {
    for allow in [&["--allow", "write"][..], &[]] {
        let off = work("none", None, allow);
        assert_eq!(off.requests.len(), 2);
        assert_eq!(off.code == Some(0), !allow.is_empty(), "{}", off.warned);
        assert_eq!(off.file.is_some(), !allow.is_empty());
        for (name, village, step) in [
            ("a day nobody ran", village(10, 9), "life_gap"),
            // The gateway refuses their requests, so every step of theirs fails.
            ("a failing village", village(1, 10), "life/a/0/wake"),
        ] {
            let on = work("cradle", Some(village), allow);
            assert!(on.seat.contains(step), "{name} never ran: {}", on.seat);
            assert_eq!(on.code, off.code, "{name}: {}", on.warned);
            assert_eq!(on.said, off.said, "{name}");
            // The village may say that its own step failed or waits, and nothing else. It says
            // that it waits only when the work outlasts its first retry.
            let warned: Vec<_> = on.warned.lines().collect();
            let of_work = warned.iter().filter(|l| {
                !l.starts_with("psyche: world ")
                    && !l.starts_with("psyche: waiting for world until ")
            });
            assert!(of_work.copied().eq(off.warned.lines()), "{warned:?}");
            assert_eq!(on.file, off.file, "{name}");
            assert_eq!(on.requests, off.requests, "{name}");
        }
    }
}
