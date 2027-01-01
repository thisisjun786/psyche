// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::store::{StoreError, Writer};
use psys_session_journal::{FileStore, Store};
use psys_types::{Json, Owner, SessionKey};
use std::{
    env, fs,
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
};

struct Journal(PathBuf);

impl Journal {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!("psyche-record-{}-{id}", process::id()));
            match fs::create_dir(&path) {
                Ok(_) => return Self(path.join("session.jsonl")),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn store(&self) -> FileStore {
        FileStore::open(&self.0).unwrap()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "person", "agent").unwrap(),
        name: "session\nname".into(),
    }
}

fn values() -> [Json; 2] {
    [
        Json(" {\n \"z\": 1, \"a\": \"a\\nb\" } ".into()),
        Json("[true,null]".into()),
    ]
}

#[tokio::test]
async fn second_process_is_refused_until_drop() {
    const CHILD: &str = "PSYCHE_RECORD_CHILD_FILE";
    if let Some(path) = env::var_os(CHILD) {
        let store = FileStore::open(path).unwrap();
        assert!(matches!(store.open(key()).await, Err(StoreError::Taken)));
        process::exit(42);
    }
    let journal = Journal::new();
    let store = journal.store();
    store.open(key()).await.unwrap();
    let status = process::Command::new(env::current_exe().unwrap())
        .args(["--exact", "second_process_is_refused_until_drop"])
        .env(CHILD, &journal.0)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    drop(store);
    journal.store().open(key()).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn killed_writer_releases_lock_while_its_child_is_alive() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    const WRITER: &str = "PSYCHE_RECORD_WRITER_FILE";
    if let Some(name) = env::var_os(WRITER) {
        // Open by bare filename inside the temporary directory.
        let store = FileStore::open(name).unwrap();
        let mut writer = store.open(key()).await.unwrap().writer;
        let mut after = store.append(&mut writer, 0, &values()).await.unwrap();
        // The grandchild inherits the test parent's pipes and waits for a ping.
        let mut child = process::Command::new("sh")
            .args(["-c", "echo ready; read -r ping && echo alive; read -r done"])
            .spawn()
            .unwrap();
        while child.try_wait().unwrap().is_none() {
            after = store.append(&mut writer, after, &values()).await.unwrap();
        }
        panic!("child exited before writer was killed");
    }

    let journal = Journal::new();
    let mut writer = process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "killed_writer_releases_lock_while_its_child_is_alive",
            "--nocapture",
        ])
        .current_dir(journal.0.parent().unwrap())
        .env(WRITER, journal.0.file_name().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = writer.stdin.take().unwrap();
    let mut replies = BufReader::new(writer.stdout.take().unwrap()).lines();
    assert!(
        replies
            .by_ref()
            .any(|line| line.unwrap().ends_with("ready"))
    );
    writer.kill().unwrap();
    writer.wait().unwrap();
    let store = journal.store();
    let recovered = store.open(key()).await.unwrap();
    writeln!(pipe, "ping").unwrap();
    assert_eq!(replies.next().unwrap().unwrap(), "alive");
    writeln!(pipe, "done").unwrap();
    assert!(!recovered.lines.is_empty());
    assert!(recovered.lines.chunks(2).all(|pair| pair == values()));
}

#[tokio::test]
async fn torn_batch_is_removed_and_reported_before_next_append() {
    let journal = Journal::new();
    let store = journal.store();
    let mut opened = store.open(key()).await.unwrap();
    assert!(!opened.torn);
    let batch = values();
    assert_eq!(store.append(&mut opened.writer, 0, &batch).await, Ok(2));
    let first = fs::read(&journal.0).unwrap();
    assert_eq!(first.iter().filter(|&&b| b == b'\n').count(), 1);
    assert_eq!(store.append(&mut opened.writer, 2, &batch).await, Ok(4));
    drop(store);
    let bytes = fs::read(&journal.0).unwrap();
    for (id, cut) in [first.len() + 1, first.len() + 32, bytes.len() - 1]
        .into_iter()
        .enumerate()
    {
        fs::write(&journal.0, &bytes[..cut]).unwrap();
        let recovered = journal.store().open(key()).await.unwrap();
        assert!(recovered.torn);
        assert_eq!(recovered.lines, batch);
        assert_eq!(fs::read(&journal.0).unwrap(), first);
        let sidecar = journal.0.with_file_name(format!("session.jsonl.torn.{id}"));
        assert_eq!(fs::read(sidecar).unwrap(), &bytes[first.len()..cut]);
    }
    let store = journal.store();
    let mut recovered = store.open(key()).await.unwrap();
    assert!(!recovered.torn);
    assert_eq!(store.append(&mut recovered.writer, 2, &batch).await, Ok(4));
    assert_eq!(fs::read(&journal.0).unwrap(), bytes);
}

#[tokio::test]
async fn damage_in_the_middle_and_new_versions_leave_every_byte_in_place() {
    let journal = Journal::new();
    let store = journal.store();
    let mut opened = store.open(key()).await.unwrap();
    store
        .append(&mut opened.writer, 0, &values())
        .await
        .unwrap();
    drop(store);
    let first = fs::read(&journal.0).unwrap();
    for (bad, error) in [
        ("{broken}\n", StoreError::Damaged { seq: 3 }),
        (
            "{\"v\":2,\"future\":true}\n",
            StoreError::Newer { version: 2 },
        ),
    ] {
        let bytes = [
            first.as_slice(),
            bad.as_bytes(),
            first.as_slice(),
            b"partial",
        ]
        .concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(journal.store().open(key()).await.err(), Some(error));
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }
}

#[tokio::test]
async fn only_current_writer_at_the_right_sequence_may_append() {
    let journal = Journal::new();
    let store = journal.store();
    let mut stale = store.open(key()).await.unwrap().writer;
    let mut current = store.open(key()).await.unwrap().writer;
    let other = SessionKey {
        name: "elsewhere".into(),
        ..key()
    };
    let mut wrong_key = Writer::issue(other.clone(), current.fence());
    let batch = values();
    assert_eq!(
        store.append(&mut stale, 0, &batch).await,
        Err(StoreError::Taken)
    );
    assert_eq!(
        store.append(&mut wrong_key, 0, &batch).await,
        Err(StoreError::Taken)
    );
    assert_eq!(
        store.append(&mut current, 1, &batch).await,
        Err(StoreError::Taken)
    );
    assert_eq!(store.append(&mut current, 0, &batch).await, Ok(2));
    assert_eq!(
        store.append(&mut current, 0, &batch).await,
        Err(StoreError::Taken)
    );
    drop(store);
    assert!(matches!(
        journal.store().open(other).await,
        Err(StoreError::Taken)
    ));
    assert_eq!(journal.store().open(key()).await.unwrap().lines, batch);
}

#[tokio::test]
async fn unsure_invalidates_writer_and_never_commits_half_a_batch() {
    let journal = Journal::new();
    let store = journal.store();
    let mut writer = store.open(key()).await.unwrap().writer;
    let mut batch = values();
    batch[1] = Json("incomplete".into());
    assert!(matches!(
        store.append(&mut writer, 0, &batch).await,
        Err(StoreError::Unsure(_))
    ));
    assert_eq!(
        store.append(&mut writer, 0, &values()).await,
        Err(StoreError::Taken)
    );
    let mut recovered = store.open(key()).await.unwrap();
    assert!(recovered.lines.is_empty());
    assert_eq!(
        store.append(&mut recovered.writer, 0, &values()).await,
        Ok(2)
    );
}

fn sign_batch(object_without_close: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(object_without_close.as_bytes())
        .chain_update(b"}")
        .finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{object_without_close},\"sha256\":\"{hex}\"}}\n").into_bytes()
}

fn session_json(name: &str) -> String {
    serde_json::json!({
        "product": "app",
        "person": "person",
        "agent": "agent",
        "name": name,
    })
    .to_string()
}

#[tokio::test]
async fn batch_scan_preserves_every_error_variant_and_torn_handling() {
    let me = session_json("session\nname");
    let other = session_json("other");
    let bad_sha = "0".repeat(64);

    let seed = || {
        let journal = Journal::new();
        let bytes = sign_batch(&format!(
            r#"{{"v":1,"seq":1,"session":{me},"lines":["1","2"]"#
        ));
        fs::write(&journal.0, &bytes).unwrap();
        (journal, bytes)
    };

    // 1. Newer version with a valid Batch shape (both `v` and `version` alias).
    for line in [
        sign_batch(&format!(r#"{{"v":2,"seq":3,"session":{me},"lines":["3"]"#)),
        sign_batch(&format!(
            r#"{{"version":2,"seq":3,"session":{me},"lines":["3"]"#
        )),
    ] {
        let (journal, first) = seed();
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Newer { version: 2 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 2. Newer version with an unknown shape.
    {
        let (journal, first) = seed();
        let line = sign_batch(r#"{"v":2,"future":true"#);
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Newer { version: 2 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 3. Newer version with a bad checksum (valid shape and unknown shape).
    for raw in [
        format!(r#"{{"v":2,"seq":3,"session":{me},"lines":["3"],"sha256":"{bad_sha}"}}"#),
        format!(r#"{{"v":2,"future":true,"sha256":"{bad_sha}"}}"#),
    ] {
        let (journal, first) = seed();
        let bytes = [first.as_slice(), raw.as_bytes(), b"\n"].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Newer { version: 2 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 4. Version 0 or missing `v` (with valid checksum).
    for body in [
        format!(r#"{{"v":0,"seq":3,"session":{me},"lines":["3"]"#),
        format!(r#"{{"seq":3,"session":{me},"lines":["3"]"#),
    ] {
        let (journal, first) = seed();
        let line = sign_batch(&body);
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 5. Bad checksum in the middle.
    {
        let (journal, first) = seed();
        let mid = format!(r#"{{"v":1,"seq":3,"session":{me},"lines":["3"],"sha256":"{bad_sha}"}}"#);
        let tail = sign_batch(&format!(r#"{{"v":1,"seq":4,"session":{me},"lines":["4"]"#));
        let bytes = [first.as_slice(), mid.as_bytes(), b"\n", tail.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 6. Bad checksum on the last line.
    {
        let (journal, first) = seed();
        let last =
            format!(r#"{{"v":1,"seq":3,"session":{me},"lines":["3"],"sha256":"{bad_sha}"}}"#);
        let tail = [last.as_bytes(), b"\n"].concat();
        let bytes = [first.as_slice(), tail.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        let opened = journal.store().open(key()).await.unwrap();
        assert!(opened.torn);
        assert_eq!(opened.lines.len(), 2);
        assert_eq!(fs::read(&journal.0).unwrap(), first);
        assert_eq!(
            fs::read(journal.0.with_file_name("session.jsonl.torn.0")).unwrap(),
            tail
        );
    }

    // 7. Cut last line (mid-JSON cut and valid signed JSON missing trailing newline).
    let valid_next = sign_batch(&format!(r#"{{"v":1,"seq":3,"session":{me},"lines":["3"]"#));
    for cut in [valid_next.len() / 2, valid_next.len() - 1] {
        let (journal, first) = seed();
        let tail = &valid_next[..cut];
        let bytes = [first.as_slice(), tail].concat();
        fs::write(&journal.0, &bytes).unwrap();
        let opened = journal.store().open(key()).await.unwrap();
        assert!(opened.torn);
        assert_eq!(opened.lines.len(), 2);
        assert_eq!(fs::read(&journal.0).unwrap(), first);
        assert_eq!(
            fs::read(journal.0.with_file_name("session.jsonl.torn.0")).unwrap(),
            tail
        );
    }

    // 8. Wrong session: first line -> Taken; later line -> Damaged.
    {
        let journal = Journal::new();
        let line = sign_batch(&format!(
            r#"{{"v":1,"seq":1,"session":{other},"lines":["1"]"#
        ));
        fs::write(&journal.0, &line).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Taken)
        );
        assert_eq!(fs::read(&journal.0).unwrap(), line);
    }
    {
        let (journal, first) = seed();
        let line = sign_batch(&format!(
            r#"{{"v":1,"seq":3,"session":{other},"lines":["3"]"#
        ));
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 9. Wrong sequence (first line and later line).
    {
        let journal = Journal::new();
        let line = sign_batch(&format!(r#"{{"v":1,"seq":2,"session":{me},"lines":["1"]"#));
        fs::write(&journal.0, &line).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 1 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), line);
    }
    {
        let (journal, first) = seed();
        let line = sign_batch(&format!(r#"{{"v":1,"seq":1,"session":{me},"lines":["3"]"#));
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }

    // 10. Empty lines: signed empty `lines: []`, blank line in middle, blank line at EOF.
    {
        let (journal, first) = seed();
        let line = sign_batch(&format!(r#"{{"v":1,"seq":3,"session":{me},"lines":[]"#));
        let bytes = [first.as_slice(), line.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }
    {
        let (journal, first) = seed();
        let bytes = [first.as_slice(), b"\n", first.as_slice()].concat();
        fs::write(&journal.0, &bytes).unwrap();
        assert_eq!(
            journal.store().open(key()).await.err(),
            Some(StoreError::Damaged { seq: 3 })
        );
        assert_eq!(fs::read(&journal.0).unwrap(), bytes);
    }
    {
        let (journal, first) = seed();
        let bytes = [first.as_slice(), b"\n"].concat();
        fs::write(&journal.0, &bytes).unwrap();
        let opened = journal.store().open(key()).await.unwrap();
        assert!(opened.torn);
        assert_eq!(opened.lines.len(), 2);
        assert_eq!(fs::read(&journal.0).unwrap(), first);
        assert_eq!(
            fs::read(journal.0.with_file_name("session.jsonl.torn.0")).unwrap(),
            b"\n"
        );
    }
}
