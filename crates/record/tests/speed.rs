// SPDX-License-Identifier: AGPL-3.0-only
//! How long a person waits for the files of a long conversation. Every time
//! includes the disk, and every round checks what it got:
//! `cargo test --release -p psys-session-journal --test speed -- --ignored --nocapture`
#![cfg(unix)]
use psys_outlets::media::{Attachment, LIMIT, attach};
use psys_permission::{Gate, Rules};
use psys_session_journal::{Session, SessionStore, Sessions};
use psys_types::*;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// To compare two versions, run their builds in turn on the same disk.
const ROUNDS: usize = 3;
/// Three files fill a request.
const EACH: usize = LIMIT as usize / 3;
const SESSIONS: u64 = 40;
const EXCHANGES: u64 = 150;

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("bench", "person", "agent").unwrap(),
        name: name.into(),
    }
}

/// Contents without a pattern, as in a picture.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut bytes = b"%PDF-1.7 ".to_vec();
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

fn file(seed: u64, len: usize) -> Attachment {
    attach(&format!("{seed}.pdf"), noise(seed, len)).unwrap()
}

async fn session(db: &Sessions, name: &str) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let store = db.create(&key(name)).unwrap();
    let mut session = Session::open(key(name), RunId(1), &gate, store)
        .await
        .unwrap();
    let opening = Opening {
        affinity: key(name),
        format: Format::Responses,
        model: "m".into(),
        effort: String::new(),
        thinking: None,
        max_output: 20,
        lane: Lane("chat".into()),
        fixed: "f".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    };
    session
        .record(Entry::Opened(Box::new(opening)))
        .await
        .unwrap();
    session
}

async fn resume(db: &Sessions, name: &str) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let store = db.resume(&key(name)).unwrap();
    Session::open(key(name), RunId(1), &gate, store)
        .await
        .unwrap()
}

/// Exchanges with a tool result of 4 KB each, and a file in every tenth.
async fn talk(session: &mut Session<SessionStore>, of: u64) -> Vec<SourceRef> {
    let log = "warning: unused import in crates/record/src/files.rs\n".repeat(80);
    let mut batch = Vec::new();
    let mut holds = Vec::new();
    for n in 0..EXCHANGES {
        let mut files = vec![];
        if n % 10 == 0 {
            let new = file(of * EXCHANGES + n, 2 << 10);
            let (saved, hold) = session.files().unwrap().put(vec![new]).await.unwrap();
            files = saved;
            holds.push(hold);
        }
        let id = MessageId(n + 1);
        let call = format!("call-{n}");
        let answer = |blocks, end| Entry::Answer {
            request: n,
            attempt: 1,
            answer: Answer {
                blocks,
                end: Some(end),
                native_stop: None,
            },
        };
        batch.extend([
            Entry::Words(Message {
                id,
                delivery: Delivery::Immediate,
                text: format!(
                    "This is file {n} of talk {of}. Compare it with the one before. \
                     Then run the build again and tell me what it says!"
                ),
                files,
                speaker: None,
            }),
            Entry::Placed(id),
            answer(
                vec![Block::Call {
                    id: call.clone(),
                    item_id: None,
                    tool: "shell".into(),
                    args: Json(r#"{"command":"cargo check"}"#.into()),
                }],
                Stop::Calls,
            ),
            Entry::ToolResult {
                id: call,
                text: log.clone(),
                how: How::Done,
                view: 0..usize::MAX,
                from: vec![],
                gaps: vec![],
                repeats: vec![],
                files: vec![],
            },
            answer(
                vec![Block::Text(format!("It warns about import {n}."))],
                Stop::Done,
            ),
        ]);
    }
    let items = session.record_batch(batch).await.unwrap();
    holds.into_iter().for_each(|hold| hold.commit());
    let said = items
        .iter()
        .filter(|item| matches!(&item.event, Entry::Words(m) if !m.files.is_empty()));
    said.map(|item| session.line_source(item, 0)).collect()
}

fn show(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let ms = |time: &Duration| time.as_secs_f64() * 1e3;
    println!(
        "{what:<58} {:>8.2} ms  ({:.2} to {:.2}, {} rounds)",
        ms(&times[times.len() / 2]),
        ms(&times[0]),
        ms(times.last().unwrap()),
        times.len()
    );
}

fn originals(root: &Path) -> usize {
    let owner = std::fs::read_dir(root).unwrap().next().unwrap().unwrap();
    let files = std::fs::read_dir(owner.path().join("files")).unwrap();
    files
        .filter(|file| file.as_ref().unwrap().file_name().len() == 64)
        .count()
}

#[tokio::test]
#[ignore = "a measurement, run it alone in a release build"]
async fn files_of_one_request() {
    let (mut saves, mut agains, mut firsts, mut steps) = (vec![], vec![], vec![], vec![]);
    let all: Vec<_> = (1..=3).map(|n| file(n, EACH)).collect();
    for _ in 0..ROUNDS {
        let root = tempfile::tempdir_in(".").unwrap();
        let db = Sessions::at(root.path());
        let one = session(&db, "main").await;
        let store = one.files().unwrap();
        let start = Instant::now();
        let (files, hold) = store.put(all.clone()).await.unwrap();
        hold.commit();
        saves.push(start.elapsed());
        let start = Instant::now();
        let (again, hold) = store.put(all.clone()).await.unwrap();
        hold.commit();
        agains.push(start.elapsed());
        assert_eq!(again, files);
        // Each step of an answer that calls tools sends the whole request.
        for step in 0..10 {
            let start = Instant::now();
            let mut size = 0;
            for file in &files {
                size += store.load(file).await.unwrap().unwrap().len();
            }
            let took = start.elapsed();
            assert_eq!(size, EACH.div_ceil(3) * 4 * 3);
            if step == 0 { &mut firsts } else { &mut steps }.push(took);
        }
    }
    show("save 3 files of 15 MiB", saves);
    show("save the same 3 files again", agains);
    show("load 45 MiB for the first request", firsts);
    show("load 45 MiB for each later request", steps);
}

#[tokio::test]
#[ignore = "a measurement, run it alone in a release build"]
async fn an_owner_with_many_conversations() {
    let (mut withdrawals, mut recoveries, mut opens, mut backups) =
        (vec![], vec![], vec![], vec![]);
    let mut tenths = vec![];
    for _ in 0..ROUNDS {
        let root = tempfile::tempdir_in(".").unwrap();
        let db = Sessions::at(root.path());
        let mut said = vec![];
        for of in 0..SESSIONS {
            let mut one = session(&db, &format!("talk-{of}")).await;
            let lines = talk(&mut one, of).await;
            if of == 0 {
                said = lines;
            }
        }
        let before = originals(root.path());
        assert_eq!(before as u64, SESSIONS * EXCHANGES / 10);

        let start = Instant::now();
        let backup = db.backup_journals().unwrap();
        backups.push(start.elapsed());
        assert_eq!(backup.len() as u64, SESSIONS);

        let start = Instant::now();
        let mut one = resume(&db, "talk-0").await;
        opens.push(start.elapsed());
        // A process that ended before it recorded the message of this file.
        drop(one.files().unwrap().put(vec![file(1 << 40, 2 << 10)]).await);
        drop(one);
        assert_eq!(originals(root.path()), before + 1);
        let start = Instant::now();
        one = resume(&db, "talk-0").await;
        recoveries.push(start.elapsed());
        assert_eq!(originals(root.path()), before);

        for (n, line) in said[..10].iter().enumerate() {
            let start = Instant::now();
            one.purge_withdrawals(std::slice::from_ref(line))
                .await
                .unwrap();
            match n {
                0 => withdrawals.push(start.elapsed()),
                9 => tenths.push(start.elapsed()),
                _ => {}
            }
            assert_eq!(originals(root.path()), before - 1 - n);
        }
    }
    show("open one of 40 conversations", opens);
    show(
        "open it after an interrupted message with a file",
        recoveries,
    );
    show("withdraw a message with a file", withdrawals);
    show("withdraw a tenth one", tenths);
    show("back up all 40 with their files", backups);
}
