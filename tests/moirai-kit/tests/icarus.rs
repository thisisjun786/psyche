// SPDX-License-Identifier: AGPL-3.0-only
mod support;

use psys_cognition::mind::engine::{NAME, kind};
use psys_mock_gateway::{MockGateway, Reply};
use psys_outlets::{
    commit::RecordReader,
    past::{Past, What},
};
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Sessions;
use psys_types::{Entry, SessionKey};
use serde_json::json;
use std::{
    env, fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use support::{App, owner};

/// Long enough that recall prefers the statement drawn from it. A note shows only
/// one of them, and a short original would stand for its own paraphrase.
const ORIGINAL: &str = "I stored two amber telescopes. Each one sits in its own padded case on \
    the upper shelf, with the tripod legs folded underneath, the lens caps taped shut, and a \
    handwritten label that gives the date of the last cleaning and the name of whoever did it.";
const PARAPHRASE: &str = "I stored 2 amber telescopes.";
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

fn gateway() -> MockGateway {
    let draw = json!({"claims":[
        {"line":2,"holder":"Ada","text":PARAPHRASE,"kind":"event"},
        {"line":1,"holder":"Rin","text":OTHER,"kind":"fact"}
    ]});
    MockGateway::start(vec![
        reply(ORIGINAL),
        reply(&draw.to_string()),
        reply("Noted."),
        reply("Noted."),
    ])
}

const ROOT: &str = "MOIRAI_KIT_ROOT";
const PHASE: &str = "MOIRAI_KIT_PHASE";
const QUERY: &str = "What do we know about telescopes and compass?";

async fn before(root: &Path) {
    let app = App::new(root).await;
    let chat = app.chat("source", OTHER, ORIGINAL).await;
    chat.close().await.unwrap();
    app.commit(3).await;
    let rows = app.rows().await;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .filter(|r| r.proposal.kind == kind::DOUBT)
            .count(),
        0
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.proposal.kind == kind::LEFT_OUT)
            .count(),
        1
    );
    assert_eq!(app.claims().await, [PARAPHRASE, OTHER]);
    fs::File::create_new(root.join("committed")).unwrap();
    std::future::pending::<()>().await;
}

async fn after(root: &Path) {
    let app = App::new(root).await;
    let first = app.rows().await;
    assert_eq!(first.len(), 3);
    app.quiet().await;
    let rows = app.rows().await;
    assert_eq!(rows, first);
    assert_eq!(app.claims().await, [PARAPHRASE, OTHER]);
    let done = app.seat.done(NAME, &owner(), 0, 10).await.unwrap();
    assert_eq!(done.len(), 1);
    assert!(done[0].1.0.starts_with("form/"));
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
        rows[0].proposal.made_from,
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
    assert!(text.contains(PARAPHRASE), "{text}");
    assert!(!text.contains(ORIGINAL), "{text}");
    assert!(from.contains(&line.source));
    assert!(
        from.iter()
            .any(|r| r.id == format!("record:{}", rows[0].seq))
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
    assert!(text.contains(OTHER), "{text}");
    assert!(!text.contains("amber"));
    assert!(!from.contains(&line.source));
    last.close().await.unwrap();
}

fn child(root: &Path, server: &MockGateway, phase: &str) -> Command {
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
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|r| r.path == "/v1/messages"));
    let body = |n: usize| requests[n].body["messages"].to_string();
    assert!(body(0).contains(OTHER));
    assert!(body(1).contains(ORIGINAL) && body(1).contains(OTHER));
    let extraction = &requests[1].body;
    assert_eq!(extraction["thinking"], json!({"type":"disabled"}));
    let item = &extraction["output_config"]["format"]["schema"]["properties"]["claims"]["items"];
    assert_eq!(item["required"], json!(["line", "text", "holder", "kind"]));
    assert!(item["properties"].get("quote").is_none());
    assert!(body(2).contains(PARAPHRASE) && body(2).contains(QUERY));
    assert!(body(3).contains(OTHER) && !body(3).contains("amber"));
}
