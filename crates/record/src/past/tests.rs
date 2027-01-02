// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{Session, SessionStore};
use psys_permission::{Gate, Rules};
use std::{
    fs::{self, File},
    path::PathBuf,
    time::{Duration, SystemTime},
};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> (Self, Sessions) {
        let path = std::env::temp_dir().join(format!("past-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let db = Sessions::at(&path);
        (Self(path), db)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "user", "agent").unwrap(),
        name: name.into(),
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

/// One ended run holding a note that cites `cited`.
async fn session(db: &Sessions, name: &str, cited: &str) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let file = db.create(&key(name)).unwrap();
    let mut s = Session::open(key(name), RunId(1), &gate, file)
        .await
        .unwrap();
    let opening = Opening {
        affinity: key(name),
        format: Format::Messages,
        model: "model".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 10,
        lane: Lane("lane".into()),
        fixed: "fixed".into(),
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
    let note = Note {
        text: format!("saffron {name}"),
        from: vec![source(cited)],
        seen: Seen::Everyone,
    };
    let ended = Entry::Ended {
        why: "done".into(),
        answer: None,
    };
    let entries = vec![
        Entry::Opened(Box::new(opening)),
        Entry::Note("context".into(), note),
        ended,
    ];
    s.record_batch_at(At(1), entries).await.unwrap();
    s
}

/// Let the last write be `ago` seconds old, as it is for most sessions.
fn age(db: &Sessions, name: &str, ago: u64) {
    let path = db.path(&key(name));
    let file = File::options().append(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(ago))
        .unwrap();
}

fn outline(db: &Sessions, name: &str) -> Option<Arc<Journal>> {
    db.outlines.get(&key(name))
}

#[tokio::test]
async fn an_unchanged_journal_is_not_read_again_and_a_changed_one_is() {
    let (_folder, db) = Folder::new("unchanged");
    let owner = &key("a").owner;
    let mut a = session(&db, "a", "one").await;
    drop(session(&db, "b", "two").await);
    age(&db, "a", 60);
    age(&db, "b", 60);
    let before = db.ended(owner).await.unwrap();
    assert_eq!(before.len(), 2);
    let (first, second) = (outline(&db, "a").unwrap(), outline(&db, "b").unwrap());
    // Clones of a handle share what was read.
    let clone = db.clone();
    for (source, _) in &before {
        assert!(clone.stretch(owner, source).await.unwrap().is_some());
        assert_eq!(clone.ended(owner).await.unwrap(), before);
    }
    assert!(Arc::ptr_eq(&first, &outline(&db, "a").unwrap()));
    assert!(Arc::ptr_eq(&second, &outline(&db, "b").unwrap()));

    // A withdrawal in one journal reaches a note in another at once.
    let fall = source("two");
    a.record_at(At(2), Entry::Withdrawn { source: fall })
        .await
        .unwrap();
    // Once as a fresh write and once settled.
    for ago in [0, 50] {
        age(&db, "a", ago);
        let after = db.ended(owner).await.unwrap();
        assert_eq!(after, Sessions::at(&db.root).ended(owner).await.unwrap());
        assert_eq!(after[0], before[0]);
        assert!(after[1].0.revision > before[1].0.revision);
        assert_eq!(db.stretch(owner, &before[1].0).await.unwrap(), None);
        let left = db.stretch(owner, &after[1].0).await.unwrap().unwrap();
        assert!(left.lines.is_empty());
    }
    assert!(!Arc::ptr_eq(&first, &outline(&db, "a").unwrap()));
    assert!(Arc::ptr_eq(&second, &outline(&db, "b").unwrap()));
}

#[tokio::test]
async fn runs_that_end_in_the_same_millisecond_keep_their_order() {
    let (_folder, db) = Folder::new("same-time");
    let mut a = session(&db, "a", "one").await;
    for n in 2..=11 {
        a.run = RunId(n);
        let ended = Entry::Ended {
            why: "done".into(),
            answer: None,
        };
        a.record_batch_at(At(1), vec![ended]).await.unwrap();
    }
    let ended = db.ended(&key("a").owner).await.unwrap();
    let runs: Vec<u64> = ended
        .iter()
        .map(|(source, _)| turn_of(source).unwrap().1)
        .collect();
    assert_eq!(runs, (1..=11).collect::<Vec<_>>());
}

#[test]
fn runs_are_ordered_by_end_then_session_then_number() {
    let run = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    crate::cases::check(15, |from| {
        let dir = tempfile::tempdir().unwrap();
        let db = Sessions::at(dir.path());
        // Few times and many runs, so that most of them share one.
        let mut expected = vec![];
        for name in ["a", "b"] {
            run.block_on(async {
                let mut s = session(&db, name, "one").await;
                expected.push((1, name, 1));
                let mut at = 1;
                for n in 2..3 + from.pick(20) as u64 {
                    at += from.pick(4) as u64 / 3;
                    s.run = RunId(n);
                    let why = "done".into();
                    let ended = Entry::Ended { why, answer: None };
                    s.record_batch_at(At(at), vec![ended]).await.unwrap();
                    expected.push((at, name, n));
                }
            });
        }
        expected.sort_unstable();
        let ended = run.block_on(db.ended(&key("a").owner)).unwrap();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(at, name, run)| (format!("run/{}/{run}", crate::identity(&key(name))), At(at)))
            .collect();
        let found: Vec<_> = ended.into_iter().map(|(s, at)| (s.id, at)).collect();
        assert_eq!(found, expected);
    });
}

#[tokio::test]
async fn a_recent_write_is_read_again_and_a_removed_file_is_forgotten() {
    let (_folder, db) = Folder::new("recent");
    let owner = &key("a").owner;
    drop(session(&db, "a", "one").await);
    assert_eq!(db.ended(owner).await.unwrap().len(), 1);
    assert!(outline(&db, "a").is_none());
    age(&db, "a", 60);
    assert_eq!(db.ended(owner).await.unwrap().len(), 1);
    assert!(outline(&db, "a").is_some());
    fs::remove_file(db.path(&key("a"))).unwrap();
    assert!(db.ended(owner).await.unwrap().is_empty());
    assert!(outline(&db, "a").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn a_rewrite_that_restores_the_length_and_time_is_noticed() {
    let (_folder, db) = Folder::new("rewrite");
    let owner = &key("a").owner;
    drop(session(&db, "a", "one").await);
    age(&db, "a", 60);
    assert_eq!(db.ended(owner).await.unwrap().len(), 1);
    let path = db.path(&key("a"));
    let old = fs::metadata(&path).unwrap();
    let damaged = fs::read_to_string(&path).unwrap().replace("saff", "Saff");
    fs::write(&path, damaged).unwrap();
    let file = File::options().append(true).open(&path).unwrap();
    file.set_modified(old.modified().unwrap()).unwrap();
    assert_eq!(file.metadata().unwrap().len(), old.len());
    assert!(db.ended(owner).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_outline_keeps_no_words() {
    let (_folder, db) = Folder::new("words");
    let owner = &key("a").owner;
    drop(session(&db, "a", "one").await);
    age(&db, "a", 60);
    let (source, _) = db.ended(owner).await.unwrap().remove(0);
    let full = db.stretch(owner, &source).await.unwrap().unwrap();
    assert!(format!("{full:?}").contains("saffron"));
    let kept = outline(&db, "a").unwrap();
    assert!(!format!("{:?}", kept.items).contains("saffron"));
}
