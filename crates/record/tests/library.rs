// SPDX-License-Identifier: AGPL-3.0-only
//! Originals in the one store of an installation. The journals still decide
//! which of them stay, and those of earlier versions stay readable.
use base64::{Engine, engine::general_purpose::STANDARD};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, Library, Pieces, StoreError, Stored},
};
use psys_permission::{Gate, Rules};
use psys_session_journal::{FileStore, Session, Sessions};
use psys_types::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

/// A store in memory: owner and hash to bytes.
type Held = Arc<Mutex<BTreeMap<(String, String), Arc<[u8]>>>>;

#[derive(Clone, Debug, Default)]
struct Shared(Held);
#[derive(Debug)]
struct Part(Shared, String);
struct NoHold;
impl Hold for NoHold {
    fn commit(self: Box<Self>) {}
}

fn hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Library for Shared {
    fn of(&self, owner: &Owner) -> Arc<dyn Files> {
        Arc::new(Part(self.clone(), owner.person().into()))
    }
    fn keep<'a>(
        &'a self,
        owner: &'a Owner,
        live: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        // As the real one does, go on where the caller cannot block it.
        let (held, owner) = (self.0.clone(), owner.person().to_owned());
        Box::pin(async move {
            let done = std::thread::spawn(move || {
                let mut held = held.lock().unwrap();
                held.retain(|(of, sha256), _| *of != owner || live.contains(sha256));
            });
            tokio::task::yield_now().await;
            done.join()
                .map_err(|_| StoreError::Unsure("stopped".into()))
        })
    }
}

impl Part {
    fn save(&self, name: &str, mime: &str, bytes: Vec<u8>) -> FileRef {
        let (sha256, size) = (hash(&bytes), bytes.len() as u64);
        let key = (self.1.clone(), sha256.clone());
        self.0.0.lock().unwrap().insert(key, bytes.into());
        FileRef {
            sha256,
            size,
            mime: mime.into(),
            name: name.into(),
        }
    }
    fn find(&self, file: &FileRef) -> Option<Arc<[u8]>> {
        let key = (self.1.clone(), file.sha256.clone());
        self.0.0.lock().unwrap().get(&key).cloned()
    }
}

/// Bytes in pieces of this many.
struct Cut(Vec<u8>, usize);
impl Pieces for Cut {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        let rest = self.0.split_off(self.0.len().min(self.1));
        let piece = std::mem::replace(&mut self.0, rest);
        Box::pin(async move { Ok((!piece.is_empty()).then_some(piece)) })
    }
}

impl Files for Part {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        let save = |file: Attachment| self.save(&file.name, &file.mime, file.bytes.to_vec());
        let named = files.into_iter().map(save).collect();
        Box::pin(async { Ok((named, Box::new(NoHold) as Box<dyn Hold>)) })
    }
    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(async move {
            let bytes = all(bytes).await.unwrap();
            let named = vec![self.save(name, mime, bytes)];
            Ok((named, Box::new(NoHold) as Box<dyn Hold>))
        })
    }
    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        let found = self.find(file).map(|bytes| STANDARD.encode(bytes).into());
        Box::pin(async { Ok(found) })
    }
    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        let found = self.find(file);
        let found = found.map(|bytes| Box::new(Cut(bytes.to_vec(), 5)) as Box<dyn Pieces>);
        Box::pin(async { Ok(found) })
    }
}

async fn all(mut bytes: Box<dyn Pieces>) -> io::Result<Vec<u8>> {
    let mut whole = vec![];
    while let Some(piece) = bytes.next().await? {
        assert!(piece.len() <= 64 << 10);
        whole.extend(piece);
    }
    Ok(whole)
}

fn key(person: &str, name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", person, "agent").unwrap(),
        name: name.into(),
    }
}

fn opening(key: &SessionKey) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key.clone(),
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
    }))
}

async fn open(db: &Sessions, key: SessionKey, new: bool) -> Session<FileStore> {
    let gate = Gate::new(Box::new(Deny));
    let store = if new {
        db.create(&key)
    } else {
        db.resume(&key)
    };
    let (store, first) = (store.unwrap(), opening(&key));
    let mut session = Session::open(key, RunId(1), &gate, store).await.unwrap();
    if new {
        session.record(first).await.unwrap();
    }
    session
}

/// Say something about a file that arrives in pieces.
async fn say(session: &mut Session<FileStore>, bytes: &[u8]) -> (SourceRef, FileRef) {
    let store = session.files().unwrap();
    let cut = Box::new(Cut(bytes.to_vec(), 7_000));
    let (files, hold) = store.add("a.mp4", "video/mp4", cut).await.unwrap();
    let file = files[0].clone();
    let id = MessageId(session.read().len() as u64 + 1);
    let items = session
        .record_batch(vec![
            Entry::Words(Message {
                id,
                delivery: Delivery::Immediate,
                text: "look".into(),
                files,
            }),
            Entry::Placed(id),
            Entry::Ended {
                why: "done".into(),
                answer: None,
            },
        ])
        .await
        .unwrap();
    hold.commit();
    (session.line_source(&items[0], 0), file)
}

async fn read(session: &Session<FileStore>, file: &FileRef) -> Option<Vec<u8>> {
    let store = session.files().unwrap();
    let loaded = store.load(file).await.unwrap();
    let opened = match store.open(file).await.unwrap() {
        Some(bytes) => Some(all(bytes).await.unwrap()),
        None => None,
    };
    assert_eq!(loaded.map(|text| STANDARD.decode(&*text).unwrap()), opened);
    opened
}

fn film(seed: u8) -> Vec<u8> {
    (0..200_000).map(|at| (at / 9) as u8 ^ seed).collect()
}

#[tokio::test]
async fn a_large_original_moves_in_pieces_beside_the_journals_as_well() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = open(&db, key("ann", "chat"), true).await;
    let (_, file) = say(&mut session, &film(1)).await;
    assert_eq!((file.size, &file.sha256), (200_000, &hash(&film(1))));
    assert_eq!(read(&session, &file).await.unwrap(), film(1));
    let mut paths = walk(root.path());
    paths.retain(|path| path.ends_with(&file.sha256));
    let mut bytes = film(1);
    bytes[199_999] ^= 1;
    std::fs::write(&paths[0], bytes).unwrap();
    let store = session.files().unwrap();
    assert!(store.load(&file).await.unwrap().is_none());
    let damaged = all(store.open(&file).await.unwrap().unwrap()).await;
    assert!(damaged.is_err(), "the last piece never comes");
}

fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn the_library_takes_new_originals_and_the_journals_decide_which_stay() {
    let root = tempfile::tempdir().unwrap();
    // A conversation from before the library.
    let old = Sessions::at(root.path());
    let mut session = open(&old, key("ann", "old"), true).await;
    let (_, before) = say(&mut session, &film(1)).await;
    drop(session);

    let shared = Shared::default();
    let db = Sessions::at(root.path()).with_library(Some(Arc::new(shared.clone())));
    let names = || -> Vec<_> { shared.0.lock().unwrap().keys().cloned().collect() };
    let mut session = open(&db, key("ann", "old"), false).await;
    assert_eq!(read(&session, &before).await.unwrap(), film(1));
    assert!(names().is_empty());
    let (_, after) = say(&mut session, &film(2)).await;
    assert_eq!(read(&session, &after).await.unwrap(), film(2));
    drop(session);
    let mut other = open(&db, key("bob", "chat"), true).await;
    let (of_bob, same) = say(&mut other, &film(2)).await;
    assert_eq!(names().len(), 2);
    assert!(
        !walk(root.path())
            .iter()
            .any(|path| path.ends_with(&same.sha256))
    );

    // What Bob withdraws goes from his part alone.
    other.purge_withdrawals(&[of_bob]).await.unwrap();
    assert_eq!(names(), [("ann".to_owned(), same.sha256.clone())]);

    // An original whose message never came goes at the next opening.
    let session = open(&db, key("ann", "old"), false).await;
    let cut = Box::new(Cut(film(3), 9_000));
    let store = session.files().unwrap();
    let (_, hold) = store.add("b.mp4", "video/mp4", cut).await.unwrap();
    assert_eq!(names().len(), 2);
    drop((hold, store, session));
    let session = open(&db, key("ann", "old"), false).await;
    assert_eq!(names(), [("ann".to_owned(), same.sha256)]);
    for (file, bytes) in [(&before, film(1)), (&after, film(2))] {
        assert_eq!(read(&session, file).await.unwrap(), bytes);
    }

    // The library stands in for a damaged original beside the journals.
    let mut paths = walk(root.path());
    paths.retain(|path| path.ends_with(&before.sha256));
    std::fs::write(&paths[0], film(7)).unwrap();
    assert!(read(&session, &before).await.is_none());
    let owner = key("ann", "old").owner;
    let cut = Box::new(Cut(film(1), 9_000));
    let part = shared.of(&owner);
    part.add("a.mp4", "video/mp4", cut).await.unwrap();
    assert_eq!(read(&session, &before).await.unwrap(), film(1));
}
