// SPDX-License-Identifier: AGPL-3.0-only
//! A deletion reports success only when no copy holds the words.
use super::*;
use crate::{
    file::folder::Folder,
    journals::{Copying, Editing, Edition, Journals, SessionStore},
};
use proptest::prelude::*;
use psys_outlets::{BoxFuture, store::Library};
use psys_types::{Answer, How, Stop};
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "../../../tests/support/store.rs"]
mod store;
use store::{OLD, create, exchange, key};

/// Files whose read or change number `fails` breaks once, as a disk or a
/// connection can.
struct Shaky {
    files: Folder,
    count: AtomicUsize,
    fails: AtomicUsize,
}

impl Shaky {
    fn step(&self) -> Result<(), StoreError> {
        match self.count.fetch_add(1, Relaxed) == self.fails.load(Relaxed) {
            true => Err(StoreError::Unsure("not now".into())),
            false => Ok(()),
        }
    }
}

impl Journals for Shaky {
    fn list(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>, StoreError> {
        self.step()?;
        self.files.list(owner)
    }
    fn lines(&self, key: &SessionKey) -> Result<Vec<Json>, StoreError> {
        self.step()?;
        self.files.lines(key)
    }
    fn first(&self, key: &SessionKey) -> Result<Option<Json>, StoreError> {
        self.step()?;
        self.files.first(key)
    }
    fn title(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        self.files.title(key)
    }
    fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        self.files.set_title(key, title)
    }
    fn create(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        self.files.create(key, library)
    }
    fn resume(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        self.files.resume(key, library)
    }
    fn held(&self, key: &SessionKey) -> io::Result<bool> {
        self.files.held(key)
    }
    fn fork<'a>(
        &'a self,
        from: &'a SessionKey,
        to: &'a SessionKey,
        copy: Copying,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.files.fork(from, to, copy)
    }
    fn edit(&self, key: &SessionKey, change: Editing) -> Result<usize, StoreError> {
        self.step()?;
        self.files.edit(key, change)
    }
}

fn holders(root: &std::path::Path) -> usize {
    let mut found = 0;
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found += holders(&path);
        } else {
            let bytes = std::fs::read(path).unwrap();
            found += usize::from(String::from_utf8_lossy(&bytes).contains(OLD));
        }
    }
    found
}

/// A conversation of its own, whose tool looked the words up.
async fn quote(db: &Sessions, name: &str, ask: u64) {
    let mut session = create(db, key(name)).await;
    exchange(&mut session, "what was it", "let me look", None).await;
    let call = Block::Call {
        id: "call".into(),
        item_id: None,
        tool: "look_back".into(),
        args: Json("{}".into()),
    };
    let entries = [
        Entry::Answer {
            request: 90,
            attempt: 1,
            answer: Answer {
                blocks: vec![call],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::ToolResult {
            id: "call".into(),
            text: OLD.into(),
            view: 0..OLD.len(),
            how: How::Done,
            from: vec![crate::past::source_of(&key("main"), &[], ask, 0, 1)],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    ];
    for entry in entries {
        session.record(entry).await.unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Each fork copies the first conversation or an earlier fork, others quote
    /// it, and the words are deleted from any fork. Every single failure is tried
    /// in turn.
    #[test]
    fn one_failure_never_leaves_a_copy_behind_a_success(
        forks in prop::collection::vec(any::<prop::sample::Index>(), 0..4),
        quotes in 0usize..3,
        from in any::<prop::sample::Index>(),
        broken in any::<bool>(),
    ) {
        let run = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for fails in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let journals = Arc::new(Shaky {
                files: Folder::new(dir.path().to_owned()),
                count: AtomicUsize::new(0),
                fails: AtomicUsize::new(usize::MAX),
            });
            let db = Sessions::with_journals(dir.path(), journals.clone());
            let mut names = vec!["main".to_owned()];
            let (ask, answer) = run.block_on(async {
                let mut session = create(&db, key("main")).await;
                let (ask, answer) = exchange(&mut session, OLD, "It is violet.", None).await;
                drop(session);
                for (at, of) in forks.iter().enumerate() {
                    let to = format!("fork{at}");
                    let of = key(&names[of.index(names.len())]);
                    db.fork(&of, answer + 1, &to).await.unwrap();
                    names.push(to);
                }
                for at in 0..quotes {
                    quote(&db, &format!("{}quote", ["a", "z"][at]), ask).await;
                }
                (ask, answer)
            });
            prop_assert_eq!(holders(dir.path()), names.len() + quotes);
            if broken {
                // Nobody can read this one, so it stands in nobody's way.
                let bad = key("bad");
                let path = crate::file::folder::path(dir.path(), &bad);
                std::fs::write(path, "broken\nlines\n").unwrap();
            }
            let asked = key(&names[from.index(names.len())]);
            journals.count.store(0, Relaxed);
            journals.fails.store(fails, Relaxed);
            match db.clear(&asked, &[ask, answer]) {
                Ok(cleared) => {
                    prop_assert_eq!(cleared, [ask, answer]);
                    prop_assert_eq!(holders(dir.path()), 0, "call {} failed unheard", fails);
                }
                Err(cause) => {
                    prop_assert_eq!(cause, StoreError::Unsure("not now".into()));
                    // Asking again finishes the rest.
                    prop_assert_eq!(db.clear(&asked, &[ask, answer]).unwrap(), [ask, answer]);
                    prop_assert_eq!(holders(dir.path()), 0);
                }
            }
            if journals.count.load(Relaxed) <= fails {
                break;
            }
        }
    }
}

#[test]
fn a_deleted_answer_keeps_as_many_parts_as_a_memory_could_name() {
    let message = serde_json::json!({"type":"message","role":"assistant","content":[
        {"type":"output_text","text":"one"},{"type":"output_text","text":"two"}]});
    let opaque = |raw: serde_json::Value| Block::Opaque {
        provider: psys_types::Format::Responses.name().into(),
        model: "fixture".into(),
        raw: Json(raw.to_string()),
    };
    let mut event = Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![
                opaque(serde_json::json!({"type":"reasoning"})),
                opaque(message),
                Block::Text("three".into()),
            ],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    for _ in 0..2 {
        assert!(blank(&mut event, WITHDRAWN));
        let Entry::Answer { answer, .. } = &event else {
            unreachable!()
        };
        assert_eq!(answer.blocks, vec![Block::Text(WITHDRAWN.into()); 4]);
    }
}
