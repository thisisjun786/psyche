// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_session_journal::Store;
use serde_json::{Value, json};

async fn open(db: &Sessions) -> Session<SessionStore> {
    let mut s = Session::open(
        key(),
        RunId(3),
        &Gate::new(Box::new(Deny)),
        db.create(&key()).unwrap(),
    )
    .await
    .unwrap()
    .with_offset_lookup(|_| Some(540));
    s.record(Entry::Opened(Box::new(settings(Format::Messages))))
        .await
        .unwrap();
    s
}

async fn offsets(db: &Sessions, name: &str) -> Vec<Option<i32>> {
    past_lines(db, name)
        .await
        .into_iter()
        .map(|l| l.utc_offset_min)
        .collect()
}

#[tokio::test]
async fn reopened_lines_keep_the_writers_offset() {
    let dir = Folder::new("zone-reopen");
    let db = Sessions::at(&dir.0);
    let mut s = open(&db).await;
    say(&mut s, 1, "first").await;
    drop(s);
    let mut s = resume(&db, &key()).await.with_offset_lookup(|_| Some(0));
    say(&mut s, 2, "second").await;
    finish(&mut s).await;
    assert_eq!(offsets(&db, &key().name).await, [Some(540), Some(0)]);
}

#[tokio::test]
async fn different_instants_keep_their_own_offsets_across_sequence_gaps() {
    let dir = Folder::new("zone-mixed");
    let db = Sessions::at(&dir.0);
    let mut s = open(&db).await.with_offset_lookup(|at| match at.0 {
        1 => Some(-210),
        2 => Some(345),
        _ => None,
    });
    s.record_at(At(1), note("first", 1, Seen::Everyone))
        .await
        .unwrap();
    s.note("untyped").await.unwrap();
    s.record_at(At(2), note("second", 2, Seen::ModelOnly))
        .await
        .unwrap();
    finish(&mut s).await;
    assert_eq!(offsets(&db, &key().name).await, [Some(-210), Some(345)]);
    let last: Value = serde_json::from_str(&s.read().last().unwrap().0).unwrap();
    assert!(last.get("utc_offset_min").is_none());
}

#[tokio::test]
async fn legacy_lines_stay_unknown_and_unchanged_beside_new_lines() {
    let dir = Folder::new("zone-old");
    let db = Sessions::at(&dir.0);
    drop(db.create(&key()).unwrap());
    let path = dir.journal();
    let old = include_bytes!("before-speakers.jsonl");
    fs::write(&path, old).unwrap();
    let mut s = resume(&db, &key()).await.with_offset_lookup(|_| Some(540));
    let mut expected = offsets(&db, &key().name).await;
    assert!(!expected.is_empty() && expected.iter().all(Option::is_none));
    assert_eq!(fs::read(&path).unwrap(), old);
    s.record(note("new", 3, Seen::Everyone)).await.unwrap();
    expected.push(Some(540));
    assert_eq!(offsets(&db, &key().name).await, expected);
    assert!(fs::read(path).unwrap().starts_with(old));
}

#[tokio::test]
async fn shortened_fork_preserves_originals_and_forwarded_withdrawal() {
    let dir = Folder::new("zone-fork");
    let db = Sessions::at(&dir.0);
    let mut s = open(&db).await;
    say(&mut s, 1, "original").await;
    let mut s = s.with_offset_lookup(|_| Some(-210));
    let cut = say(&mut s, 2, "second").await;
    let through = s
        .record(Entry::Shortened(Shortened {
            cut,
            summary: "short".into(),
            anchors: Anchors::default(),
            views: vec![],
            notes: vec![],
            from: vec![],
            reason: "manual".into(),
            marked: false,
        }))
        .await
        .unwrap()
        .seq;
    finish(&mut s).await;
    s.record(Entry::Withdrawn { source: source(99) })
        .await
        .unwrap();
    let fork = db.fork(&key(), through, "copy").await.unwrap();
    let mut child = resume(&db, &fork).await.with_offset_lookup(|_| Some(345));
    let copied: Value = serde_json::from_str(&child.read().last().unwrap().0).unwrap();
    say(&mut child, 3, "local").await;
    finish(&mut child).await;
    assert_eq!(
        offsets(&db, &fork.name).await,
        [Some(540), Some(-210), Some(345)]
    );
    assert_eq!(copied["utc_offset_min"], -210);
}

#[tokio::test]
async fn withdrawal_and_killed_writer_leave_surviving_offsets_intact() {
    use std::io::{BufRead, BufReader};
    const CHILD: &str = "PSYCHE_OFFSET_WRITER";
    if let Some(path) = env::var_os(CHILD) {
        let db = Sessions::at(PathBuf::from(path));
        let mut s = open(&db).await;
        say(&mut s, 1, "keep").await;
        let mut s = s.with_offset_lookup(|_| Some(-210));
        say(&mut s, 2, "remove").await;
        finish(&mut s).await;
        let source = past_lines(&db, &key().name).await[1].source.clone();
        s.record(Entry::Withdrawn { source }).await.unwrap();
        println!("synced");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    let dir = Folder::new("zone-kill");
    let mut child = process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "offset::withdrawal_and_killed_writer_leave_surviving_offsets_intact",
            "--nocapture",
        ])
        .env(CHILD, &dir.0)
        .stdout(process::Stdio::piped())
        .spawn()
        .unwrap();
    let synced = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .any(|l| l.unwrap().contains("synced"));
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(synced);
    let db = Sessions::at(&dir.0);
    let _session = resume(&db, &key()).await;
    let lines = past_lines(&db, &key().name).await;
    assert_eq!(said(&lines), ["keep"]);
    assert_eq!(lines[0].utc_offset_min, Some(540));
}

#[tokio::test]
async fn invalid_offset_metadata_is_damage() {
    let dir = Folder::new("zone-damage");
    let db = Sessions::at(&dir.0);
    let s = open(&db).await;
    let mut line: Value = serde_json::from_str(&s.read()[0].0).unwrap();
    for bad in [
        json!(null),
        json!("540"),
        json!(1.5),
        json!(1441),
        json!(-1441),
    ] {
        let other = SessionKey {
            name: format!("bad-{bad}"),
            ..key()
        };
        line["utc_offset_min"] = bad;
        let file = db.create(&other).unwrap();
        let mut writer = file.open(other.clone()).await.unwrap().writer;
        file.append(&mut writer, 0, &[Json(line.to_string())])
            .await
            .unwrap();
        assert!(matches!(
            db.entries(&other),
            Err(StoreError::Damaged { seq: 1 })
        ));
    }
}
