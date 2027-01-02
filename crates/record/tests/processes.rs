// SPDX-License-Identifier: AGPL-3.0-only
//! Two processes over the same files. One reads a conversation while the other withdraws
//! its lines elsewhere.
#![cfg(unix)]
#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "support/store.rs"]
mod store;
use psys_session_journal::{Sessions, owner_digest};
use psys_types::Entry;
use std::{
    env,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};
use store::{create, exchange, key, open, owner};

const ROOT: &str = "PSYCHE_TEST_WRITER_ROOT";
const TURNS: usize = 40;

/// Seconds after a write nobody trusts the time of a file. Skip them.
fn settle(root: &str) {
    let old = SystemTime::now() - Duration::from_secs(60);
    for file in fs::read_dir(format!("{root}/{}", owner_digest(&owner()))).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|kind| kind == "jsonl") {
            let file = File::options().append(true).open(path).unwrap();
            file.set_modified(old).unwrap();
        }
    }
}

/// The other process. Alone it does nothing.
#[tokio::test]
async fn writer() {
    let Ok(root) = env::var(ROOT) else { return };
    let db = Sessions::at(&root);
    let trace = db.trace(&key("read")).unwrap();
    let mut session = open(db.resume(&key("write")).unwrap(), key("write"), 2)
        .await
        .unwrap();
    for turn in 0..TURNS {
        let source = trace.source(&trace.items[1 + 4 * turn], 0);
        let entry = Entry::Withdrawn { source };
        session.record(entry).await.unwrap();
        settle(&root);
        // Not `println`, which the test runner would hold back.
        writeln!(std::io::stderr(), "withdrew {}", 2 + 4 * turn).unwrap();
    }
}

#[tokio::test]
async fn a_withdrawal_by_another_process_shows_at_once() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().to_str().unwrap();
    let db = Sessions::at(root);
    let mut session = create(&db, key("read")).await;
    for _ in 0..TURNS {
        exchange(&mut session, "the words", "a reply", None).await;
    }
    drop(session);
    drop(create(&db, key("write")).await);
    settle(root);
    assert!(db.entries(&key("read")).unwrap().withdrawn.is_empty());
    let mut writer = Command::new(env::current_exe().unwrap())
        .args(["--exact", "writer", "--nocapture"])
        .env(ROOT, root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut seen = 0;
    for line in BufReader::new(writer.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        let Some(seq) = line.strip_prefix("withdrew ") else {
            continue;
        };
        let gone = db.entries(&key("read")).unwrap().withdrawn;
        assert!(gone.contains(&seq.parse().unwrap()), "{line}: {gone:?}");
        assert!(gone.len() > seen, "nothing comes back");
        seen += 1;
    }
    assert!(writer.wait().unwrap().success());
    assert_eq!(seen, TURNS);
}
