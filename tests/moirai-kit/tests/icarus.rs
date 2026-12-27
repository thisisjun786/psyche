// SPDX-License-Identifier: MIT
mod support;

use psyche_cognition::mind::engine::{NAME, kind};
use psyche_mock_magpie::{Magpie, Reply};
use psyche_outlets::{
    commit::Commit,
    past::{Past, What},
};
use psyche_record::Sessions;
use psyche_runtime::drive::seat::FileSeat;
use psyche_types::{Entry, SessionKey};
use serde_json::json;
use std::{
    env, fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use support::{App, owner};

const ORIGINAL: &str = "I have two amber telescopes.";
const CHECKED: &str = "I have 2 amber telescopes.";
const OTHER: &str = "The vault contains a violet compass.";

fn reply(text: &str) -> Reply {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":10}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ];
    Reply::Raw(events.iter().map(|e| format!("data: {e}\n\n")).collect())
}

fn gateway() -> Magpie {
    let claim = |line, holder: &str, quote: &str, text: &str| {
        json!({"line":line,"holder":holder,"quote":quote,"text":text,"kind":"fact",
            "origin":null,"about":[],"relation":null,"from":null,"through":null,"always":false})
    };
    let draw = json!({"claims":[claim(1,"Rin",ORIGINAL,CHECKED),claim(2,"Ada",OTHER,OTHER)]});
    let check = json!({"verdicts":[{"number":1,"verdict":"supported"}]});
    Magpie::start(vec![
        reply(OTHER),
        reply(&draw.to_string()),
        reply(&check.to_string()),
        reply("Noted."),
        reply("Noted."),
    ])
}

const ROOT: &str = "MOIRAI_KIT_ROOT";
const PHASE: &str = "MOIRAI_KIT_PHASE";
const QUERY: &str = "What do we know about telescopes and compass?";

async fn before(root: &Path) {
    let app = App::new(root).await;
    let chat = app.chat("source", ORIGINAL, OTHER).await;
    chat.close().await.unwrap();
    app.commit(3).await;
    let rows = app.rows().await;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .filter(|r| r.proposal.kind == kind::DOUBT)
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.proposal.kind == kind::LEFT_OUT)
            .count(),
        1
    );
    assert_eq!(app.claims().await, [OTHER]);
    fs::File::create_new(root.join("committed")).unwrap();
    std::future::pending::<()>().await;
}

async fn after(root: &Path) {
    let app = App::new(root).await;
    let first = app.rows().await;
    assert_eq!(first.len(), 3);
    app.commit(1).await;
    app.quiet().await;
    let rows = app.rows().await;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[..3], first);
    assert_eq!(app.claims().await, [OTHER, CHECKED]);
    let done = app.seat.done(NAME, &owner(), 0, 10).await.unwrap();
    assert_eq!(done.len(), 2);
    assert!(done[0].1.0.starts_with("form/"));
    assert!(done[1].1.0.starts_with("check/"));
    let db = Sessions::at(root);
    let ended = db.ended(&owner()).await.unwrap();
    assert_eq!(ended.len(), 1);
    let talk = db.stretch(&owner(), &ended[0].0).await.unwrap().unwrap();
    let line = talk
        .lines
        .iter()
        .find(|l| matches!(&l.what,What::Said{text,..} if text==ORIGINAL))
        .unwrap();
    assert_eq!(
        rows[3].proposal.made_from,
        std::slice::from_ref(&line.source)
    );
    let later = app.chat("later", QUERY, "Noted.").await;
    let (text, from) = app.note("later").await;
    assert!(
        db.history(&SessionKey {
            owner: owner(),
            name: "later".into()
        })
        .unwrap()
        .iter()
        .all(|i| !matches!(i.event, Entry::Note(..)))
    );
    assert!(text.contains(CHECKED));
    assert!(from.contains(&line.source));
    assert!(
        from.iter()
            .any(|r| r.id == format!("record:{}", rows[3].seq))
    );
    later.forget(line.source.clone()).await.unwrap();
    later.close().await.unwrap();
    assert_eq!(app.claims().await, [OTHER]);
    let survivors = app.rows().await;
    assert_eq!(survivors.len(), 2);
    assert!(
        survivors
            .iter()
            .all(|r| !r.proposal.body.0.contains("amber"))
    );
    let fallen = app.seat.fallen_since(0, 10).await.unwrap();
    assert_eq!(fallen[0].1, line.source);
    for row in rows
        .iter()
        .filter(|r| r.proposal.made_from.contains(&line.source))
    {
        assert!(
            fallen
                .iter()
                .any(|(_, r)| r.id == format!("record:{}", row.seq))
        );
    }
    let last = app.chat("after", QUERY, "Noted.").await;
    let (text, from) = app.note("after").await;
    assert!(text.contains(OTHER));
    assert!(!text.contains("amber"));
    assert!(!from.contains(&line.source));
    last.close().await.unwrap();
}

fn child(root: &Path, server: &Magpie, phase: &str) -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", "memory_across_a_kill", "--nocapture"])
        .env(ROOT, root)
        .env(PHASE, phase)
        .env("ICARUS_BASE_URL", server.base_url())
        .env("ICARUS_API_KEY", "local-fixture")
        .stdin(Stdio::null());
    cmd
}

#[tokio::test]
async fn memory_across_a_kill() {
    if let Some(root) = env::var_os(ROOT) {
        let phase = env::var(PHASE).unwrap();
        assert!(
            env::var("ICARUS_BASE_URL")
                .unwrap()
                .starts_with("http://127.0.0.1:")
        );
        match phase.as_str() {
            "before" => before(Path::new(&root)).await,
            "after" => after(Path::new(&root)).await,
            _ => panic!("unknown phase"),
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let server = gateway();
    let mut writer = child(root, &server, "before").spawn().unwrap();
    let start = Instant::now();
    while !root.join("committed").exists() {
        if let Some(status) = writer.try_wait().unwrap() {
            panic!("first process exited early: {status}");
        }
        if start.elapsed() > Duration::from_secs(20) {
            writer.kill().unwrap();
            writer.wait().unwrap();
            panic!("no completed form step");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    writer.kill().unwrap();
    let status = writer.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );
    let seat = FileSeat::open(root.join("seat")).unwrap();
    assert_eq!(seat.read(NAME, &owner(), 0, 10).await.unwrap().len(), 3);
    assert_eq!(server.requests().len(), 2);
    assert!(child(root, &server, "after").status().unwrap().success());
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert!(requests.iter().all(|r| r.path == "/v1/messages"));
    let body = |n: usize| requests[n].body["messages"].to_string();
    assert!(body(0).contains(ORIGINAL));
    assert!(body(1).contains(ORIGINAL) && body(1).contains(OTHER));
    assert!(body(2).contains(CHECKED));
    assert!(body(3).contains(CHECKED) && body(3).contains(QUERY));
    assert!(body(4).contains(OTHER) && !body(4).contains("amber"));
}
