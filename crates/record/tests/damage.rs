// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::store::StoreError;
use psyche_permission::{Decision, Gate, Rules};
use psyche_record::{FileStore, Refused, Session, Store};
use psyche_types::{Act, Call, Json, Kind, Owner, RunId, SessionKey};
use std::{env, fs, io, path::PathBuf, process};

struct Yes;
#[path = "support/tail.rs"]
mod tail;

impl Rules for Yes {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("a", "p", "g").unwrap(),
        name: "s".into(),
    }
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        for id in 0u64.. {
            let dir = env::temp_dir().join(format!("brk-{name}-{}-{id}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir.join("session.jsonl")),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
        unreachable!()
    }

    async fn session(&self, gate: &Gate) -> Result<Session<FileStore>, StoreError> {
        Session::open(key(), RunId(1), gate, FileStore::open(&self.0).unwrap()).await
    }

    async fn write(&self, notes: &[&str]) {
        let mut s = self.session(&Gate::new(Box::new(Yes))).await.unwrap();
        for note in notes {
            s.note(note).await.unwrap();
        }
    }

    async fn open(&self) -> Result<(usize, bool), StoreError> {
        self.session(&Gate::new(Box::new(Yes)))
            .await
            .map(|s| (s.read().len(), s.torn()))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn deleted_journal_stops_the_session_without_recreating_the_file() {
    let p = Fixture::new("deleted");
    let mut session = p.session(&Gate::new(Box::new(Yes))).await.unwrap();
    session.note("saved").await.unwrap();
    fs::remove_file(&p.0).unwrap();
    let error = session.note("lost").await.unwrap_err();
    assert!(matches!(&error, StoreError::Unsure(reason) if reason.contains("deleted")));
    assert_eq!(session.note("retry").await, Err(error));
    assert_eq!(session.read().len(), 1);
    assert!(!p.0.exists());
}

#[tokio::test]
async fn moved_journal_stops_writes_even_if_the_file_returns() {
    let p = Fixture::new("moved");
    let store = FileStore::open(&p.0).unwrap();
    let mut writer = store.open(key()).await.unwrap().writer;
    let moved = p.0.with_extension("moved");
    fs::rename(&p.0, &moved).unwrap();
    let lines = [Json("1".into())];
    assert!(matches!(
        store.append(&mut writer, 0, &lines).await,
        Err(StoreError::Unsure(reason)) if reason.contains("moved")
    ));
    assert!(!p.0.exists());
    assert_eq!(fs::metadata(&moved).unwrap().len(), 0);
    fs::rename(moved, &p.0).unwrap();
    assert_eq!(
        store.append(&mut writer, 0, &lines).await,
        Err(StoreError::Taken)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn replaced_journal_leaves_both_files_untouched() {
    let p = Fixture::new("replaced");
    let mut session = p.session(&Gate::new(Box::new(Yes))).await.unwrap();
    session.note("saved").await.unwrap();
    let original = fs::read(&p.0).unwrap();
    let moved = p.0.with_extension("old");
    fs::rename(&p.0, &moved).unwrap();
    fs::write(&p.0, b"replacement").unwrap();
    assert!(matches!(
        session.note("lost").await,
        Err(StoreError::Unsure(reason)) if reason.contains("replaced")
    ));
    assert_eq!(fs::read(moved).unwrap(), original);
    assert_eq!(fs::read(&p.0).unwrap(), b"replacement");
}

#[tokio::test]
async fn open_rechecks_the_journal_before_repairing_a_torn_tail() {
    let p = Fixture::new("missing-on-open");
    fs::write(&p.0, b"partial").unwrap();
    let store = FileStore::open(&p.0).unwrap();
    let moved = p.0.with_extension("moved");
    fs::rename(&p.0, &moved).unwrap();
    assert!(matches!(
        store.open(key()).await,
        Err(StoreError::Unsure(_))
    ));
    assert_eq!(fs::read(moved).unwrap(), b"partial");
    assert!(!p.0.with_extension("jsonl.torn.0").exists());
}

#[tokio::test]
#[cfg(unix)]
async fn opening_an_existing_journal_removes_group_and_other_access() {
    use std::os::unix::fs::PermissionsExt;
    let p = Fixture::new("mode");
    p.write(&["kept"]).await;
    let before = fs::read(&p.0).unwrap();
    for mode in [0o644, 0o660] {
        fs::set_permissions(&p.0, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(p.open().await.unwrap(), (1, false));
        assert_eq!(
            fs::metadata(&p.0).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(&p.0).unwrap(), before);
    }
}

#[tokio::test]
async fn one_act_begins_once() {
    let p = Fixture::new("twice");
    let gate = Gate::new(Box::new(Yes));
    let mut s = p.session(&gate).await.unwrap();
    let call = Call {
        act: Act {
            id: 0,
            rev: 0,
            kind: Kind::Outward,
        },
        tool: "send".into(),
        args: "x".into(),
    };
    let token = || {
        let Decision::Allowed(a) = gate.decide(&key(), RunId(1), call.clone(), None) else {
            panic!("expected permission")
        };
        a
    };
    let (a, b) = (token(), token());
    assert!(s.begin(vec![a]).await.is_ok());
    assert!(
        matches!(s.begin(vec![b]).await, Err(Refused::Duplicate)),
        "the same act and revision begins twice"
    );
}

#[tokio::test]
async fn a_hole_in_the_last_line_is_a_torn_line() {
    let p = Fixture::new("hole");
    p.write(&["one", &"x".repeat(20_000)]).await;
    let mut bytes = fs::read(&p.0).unwrap();
    let n = bytes.len();
    bytes[n - 12_000..n - 8_000].fill(0);
    fs::write(&p.0, &bytes).unwrap();
    assert_eq!(
        p.open().await,
        Ok((1, true)),
        "a power cut can lose a page in the middle of the last line"
    );
    let offset = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
    assert_eq!(fs::read(&p.0).unwrap(), &bytes[..offset]);
    assert_eq!(
        fs::read(p.0.with_file_name("session.jsonl.torn.0")).unwrap(),
        &bytes[offset..]
    );
    assert_eq!(p.open().await, Ok((1, false)));
}

#[tokio::test]
async fn a_changed_letter_in_the_middle_is_seen() {
    let p = Fixture::new("flip");
    p.write(&["pay 10", "two"]).await;
    let original = fs::read_to_string(&p.0).unwrap();
    let changed = original.replacen("pay 10", "pay 90", 1);
    assert_ne!(changed, original);
    fs::write(&p.0, &changed).unwrap();
    assert_eq!(
        p.open().await,
        Err(StoreError::Damaged { seq: 1 }),
        "a changed letter is read as if it were written"
    );
    assert_eq!(fs::read_to_string(&p.0).unwrap(), changed);
}

#[tokio::test]
async fn whitespace_in_a_complete_last_batch_is_covered() {
    let p = Fixture::new("space");
    p.write(&["one", "two"]).await;
    let mut bytes = fs::read(&p.0).unwrap();
    let offset = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
    bytes.insert(offset + 1, b' ');
    fs::write(&p.0, &bytes).unwrap();
    assert_eq!(p.open().await, Ok((1, true)));
    assert_eq!(
        fs::read(p.0.with_file_name("session.jsonl.torn.0")).unwrap(),
        &bytes[offset..]
    );
}

#[tokio::test]
async fn a_missing_line_is_seen() {
    let p = Fixture::new("miss");
    p.write(&["1", "2", "3"]).await;
    let bytes = fs::read_to_string(&p.0).unwrap();
    let lines: Vec<_> = bytes.lines().collect();
    for ending in ["\n", ""] {
        let missing = format!("{}\n{}{ending}", lines[0], lines[2]);
        fs::write(&p.0, &missing).unwrap();
        assert_eq!(p.open().await, Err(StoreError::Damaged { seq: 2 }));
        assert_eq!(fs::read_to_string(&p.0).unwrap(), missing);
    }
}

#[tokio::test]
async fn a_cut_last_line_is_dropped() {
    let p = Fixture::new("cut");
    p.write(&["1", "2"]).await;
    let bytes = fs::read(&p.0).unwrap();
    for k in 1..40 {
        fs::write(&p.0, &bytes[..bytes.len() - k]).unwrap();
        assert_eq!(p.open().await, Ok((1, true)), "{k}");
    }
}

#[tokio::test]
async fn a_second_writer_is_refused() {
    let p = Fixture::new("two");
    let gate = Gate::new(Box::new(Yes));
    let _session = p.session(&gate).await.unwrap();
    assert_eq!(p.open().await, Err(StoreError::Taken));
}

#[tokio::test]
async fn every_byte_cut_discards_the_whole_typed_batch() {
    use psyche_types::*;
    let p = Fixture::new("typed");
    let gate = Gate::new(Box::new(Yes));
    let mut s = p.session(&gate).await.unwrap();
    let opening = Opening {
        affinity: key(),
        format: Format::Messages,
        model: "m".into(),
        effort: "".into(),
        thinking: None,
        max_output: 10,
        lane: Lane("l".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        parent: None,
        grant: ChildGrant {
            tools: vec![],
            folder: ".".into(),
            limits: Limits {
                turns: 1,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 100,
            },
        },
    };
    s.record_batch(vec![
        Entry::Opened(Box::new(opening)),
        Entry::PlugFailed {
            plug: "context".into(),
            outlet: "open".into(),
            why: "bad\nreply".into(),
        },
    ])
    .await
    .unwrap();
    let old = SourceRef {
        id: "memory".into(),
        revision: 1,
    };
    s.record(Entry::RebuildProgress {
        target: 2,
        upto: 1,
        summary: "partial".into(),
        from: vec![old.clone()],
    })
    .await
    .unwrap();
    s.record(Entry::Withdrawn {
        source: SourceRef {
            revision: 2,
            ..old.clone()
        },
    })
    .await
    .unwrap();
    assert!(s.rebuild_progress(2).is_some());
    let start = fs::read(&p.0).unwrap().len();
    s.record_batch(vec![
        Entry::Withdrawn { source: old },
        Entry::Note(
            "context".into(),
            Note {
                text: "updated".into(),
                from: vec![],
                seen: Seen::Everyone,
            },
        ),
    ])
    .await
    .unwrap();
    drop(s);
    let bytes = fs::read(&p.0).unwrap();
    for cut in start..=bytes.len() {
        fs::write(&p.0, &bytes[..cut]).unwrap();
        let s = p.session(&gate).await.unwrap();
        assert_eq!(
            s.read().len(),
            if cut == bytes.len() { 6 } else { 4 },
            "cut {cut}"
        );
        assert_eq!(s.rebuild_progress(2).is_some(), cut != bytes.len());
        assert!(
            matches!(&s.items().unwrap()[1].event,Entry::PlugFailed{why,..} if why=="bad\nreply")
        );
    }
}

#[tokio::test]
async fn future_item_layout_is_refused_before_reading_its_fields() {
    let p = Fixture::new("future-item");
    let store = FileStore::open(&p.0).unwrap();
    let mut writer = store.open(key()).await.unwrap().writer;
    let item = Json(r#"{"item":{"v":12,"payload":"future"}}"#.into());
    store.append(&mut writer, 0, &[item]).await.unwrap();
    drop(store);
    let bytes = fs::read(&p.0).unwrap();
    assert_eq!(p.open().await, Err(StoreError::Newer { version: 12 }));
    assert_eq!(fs::read(&p.0).unwrap(), bytes);
}
