// SPDX-License-Identifier: AGPL-3.0-only
//! Originals of attached files stay beside the journals and go with the last
//! message that names them.
#![cfg(unix)]
#[path = "support/originals.rs"]
mod originals;

use base64::{Engine, engine::general_purpose::STANDARD};
use psys_outlets::{media::Attachment, store::StoreError};
use psys_permission::{Gate, Rules};
use psys_session_journal::{FileStore, Session, SessionStore, Sessions, WITHDRAWN};
use psys_types::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

const PDF: &[u8] = b"%PDF-1.7 the lilac plan";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n roses";

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "user", "agent").unwrap(),
        name: name.into(),
    }
}

fn opening() -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key("main"),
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

async fn create(db: &Sessions, name: &str) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let store = db.create(&key(name)).unwrap();
    let mut session = Session::open(key(name), RunId(1), &gate, store)
        .await
        .unwrap();
    session.record(opening()).await.unwrap();
    session
}

async fn resume(db: &Sessions, name: &str) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let store = db.resume(&key(name)).unwrap();
    Session::open(key(name), RunId(1), &gate, store)
        .await
        .unwrap()
}

fn attachment(name: &str, bytes: &[u8]) -> Attachment {
    psys_outlets::media::attach(name, bytes).unwrap()
}

/// Say something about a file and end the exchange.
async fn say(session: &mut Session<SessionStore>, text: &str, file: Attachment) -> SourceRef {
    let (files, hold) = session.files().unwrap().put(vec![file]).await.unwrap();
    let id = MessageId(session.read().len() as u64 + 1);
    let items = session
        .record_batch(vec![
            Entry::Words(Message {
                id,
                delivery: Delivery::Immediate,
                text: text.into(),
                files,
                speaker: None,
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
    session.line_source(&items[0], 0)
}

fn folder(root: &Path) -> PathBuf {
    let owner = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
    owner.join("files")
}

/// Names of the originals and of whatever else lies there, except the lock.
fn kept(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder(root)) else {
        return vec![];
    };
    let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.filter(|name| name != ".lock").collect();
    names.sort();
    names
}

fn files(db: &Sessions, name: &str) -> Vec<FileRef> {
    let words = db.history(&key(name)).unwrap().into_iter();
    words
        .filter_map(|item| match item.event {
            Entry::Words(words) => Some(words.files),
            _ => None,
        })
        .flatten()
        .collect()
}

#[tokio::test]
async fn a_journal_holds_the_reference_and_the_folder_the_original() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    say(&mut session, "Read it.", attachment("보고서.pdf", PDF)).await;
    drop(session);
    let [file] = &files(&db, "main")[..] else {
        panic!("one file");
    };
    assert_eq!((file.size, &*file.name), (PDF.len() as u64, "보고서.pdf"));
    assert_eq!(kept(root.path()), std::slice::from_ref(&file.sha256));
    for line in resume(&db, "main").await.read() {
        assert!(!line.0.contains(&STANDARD.encode(PDF)));
    }
    // A restart reads the same bytes, and damaged ones are never sent.
    let load = || async {
        let session = resume(&db, "main").await;
        session.files().unwrap().load(file).await.unwrap()
    };
    assert_eq!(load().await.as_deref(), Some(&*STANDARD.encode(PDF)));
    fs::write(folder(root.path()).join(&file.sha256), "changed").unwrap();
    assert_eq!(load().await, None);
}

#[tokio::test]
async fn a_withdrawal_reaches_forks_and_deletes_only_the_last_original() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    let plan = say(&mut session, "The plan.", attachment("plan.pdf", PDF)).await;
    say(&mut session, "A photo.", attachment("a.png", PNG)).await;
    let last = session.items().unwrap().last().unwrap().seq;
    db.fork(&key("main"), last, "fork").await.unwrap();
    // The same file once more, in a conversation of its own.
    let mut other = create(&db, "other").await;
    let again = say(&mut other, "My copy.", attachment("copy.pdf", PDF)).await;
    drop(other);
    assert_eq!(kept(root.path()).len(), 2);

    session
        .purge_withdrawals(std::slice::from_ref(&plan))
        .await
        .unwrap();
    for name in ["main", "fork"] {
        let names: Vec<_> = files(&db, name).into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["a.png"], "{name}");
        let words = db.history(&key(name)).unwrap();
        assert!(
            words
                .iter()
                .any(|i| matches!(&i.event, Entry::Words(m) if m.text == WITHDRAWN))
        );
    }
    // Another message still names it.
    assert_eq!(kept(root.path()).len(), 2);
    drop(session);
    let mut other = resume(&db, "other").await;
    other.purge_withdrawals(&[again]).await.unwrap();
    let photo = files(&db, "main").remove(0);
    assert_eq!(kept(root.path()), [photo.sha256]);
}

#[tokio::test]
async fn a_restored_backup_brings_back_every_file_but_a_withdrawn_one() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    let plan = say(&mut session, "The plan.", attachment("plan.pdf", PDF)).await;
    say(&mut session, "A photo.", attachment("a.png", PNG)).await;
    let last = session.items().unwrap().last().unwrap().seq;
    db.fork(&key("main"), last, "fork").await.unwrap();
    drop(session);
    let backup = serde_json::to_string(&db.backup_journals().unwrap()).unwrap();
    // Both sessions name it, and one copy is enough.
    assert_eq!(backup.matches(&STANDARD.encode(PDF)).count(), 1);
    let restore = |backup: &str, fallen: &[&SourceRef]| {
        let dest = tempfile::tempdir().unwrap();
        let fallen = fallen.iter().map(|s| s.id.clone()).collect();
        Sessions::at(dest.path())
            .restore_journals(serde_json::from_str(backup).unwrap(), &fallen)
            .map(|()| dest)
    };

    let whole = restore(&backup, &[]).unwrap();
    assert_eq!(kept(whole.path()), kept(root.path()));
    // The person withdrew the message after the backup was made.
    let dest = restore(&backup, &[&plan]).unwrap();
    let restored = Sessions::at(dest.path());
    let photo = files(&restored, "fork").remove(0);
    assert_eq!(photo.name, "a.png");
    assert_eq!(kept(dest.path()), std::slice::from_ref(&photo.sha256));
    let opened = resume(&restored, "main").await;
    let loaded = opened.files().unwrap().load(&photo).await.unwrap();
    assert_eq!(loaded.as_deref(), Some(&*STANDARD.encode(PNG)));
    // Changed contents cannot pass for the original.
    let forged = backup.replace(&STANDARD.encode(PNG), &STANDARD.encode("other"));
    assert!(restore(&forged, &[]).is_err());
}

#[tokio::test]
async fn an_original_without_its_message_goes_at_the_next_opening() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    say(&mut session, "Keep.", attachment("a.png", PNG)).await;
    let store = session.files().unwrap();
    let hold = store.put(vec![attachment("plan.pdf", PDF)]).await.unwrap();
    // While a message is on its way, another session leaves its file alone.
    drop(create(&db, "other").await);
    assert_eq!(kept(root.path()).len(), 3);
    // The process ends before it records the message.
    drop((hold, session));
    drop(resume(&db, "other").await);
    let photo = files(&db, "main").remove(0);
    assert_eq!(kept(root.path()), [photo.sha256]);
}

#[tokio::test]
async fn an_unreadable_journal_keeps_every_original() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    say(&mut session, "Keep.", attachment("a.png", PNG)).await;
    drop(
        session
            .files()
            .unwrap()
            .put(vec![attachment("b.pdf", PDF)])
            .await,
    );
    drop(session);
    let owner = folder(root.path());
    let broken = owner.parent().unwrap().join("s62.jsonl");
    fs::write(&broken, "{}\n{}\n").unwrap();
    drop(create(&db, "other").await);
    assert_eq!(kept(root.path()).len(), 3);
    fs::remove_file(broken).unwrap();
    drop(resume(&db, "other").await);
    assert_eq!(kept(root.path()).len(), 1);
}

#[tokio::test]
async fn an_interrupted_line_keeps_its_original_whichever_session_opens_first() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    drop(create(&db, "other").await);
    let mut session = create(&db, "main").await;
    say(&mut session, "The plan.", attachment("plan.pdf", PDF)).await;
    // The process ends while the line is written, so its mark is still there
    // and no copy of the line exists yet.
    let store = session.files().unwrap();
    drop(store.put(vec![attachment("a.png", PNG)]).await.unwrap());
    drop((store, session));
    let plan = files(&db, "main").remove(0).sha256;
    let owner = folder(root.path()).parent().unwrap().to_owned();
    let journals = fs::read_dir(&owner).unwrap().map(|e| e.unwrap().path());
    let journal = journals
        .filter(|path| path.is_file())
        .find(|path| fs::read_to_string(path).unwrap().contains(&plan))
        .unwrap();
    let whole = fs::read(&journal).unwrap();
    fs::write(&journal, whole.strip_suffix(b"\n").unwrap()).unwrap();

    for _ in 0..2 {
        drop(resume(&db, "other").await);
        assert!(kept(root.path()).contains(&plan));
    }
    let main = resume(&db, "main").await;
    assert!(main.torn());
    drop(main);
    drop(resume(&db, "other").await);
    // Recovery saved the line. What no line names is gone, and so are the marks.
    assert_eq!(kept(root.path()), [plan]);
}

#[tokio::test]
async fn a_lone_journal_offers_no_place_for_files() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Gate::new(Box::new(Deny));
    let store = FileStore::open(dir.path().join("record")).unwrap();
    let session = Session::open(key("main"), RunId(1), &gate, store).await;
    assert!(session.unwrap().files().is_none());
}

#[tokio::test]
async fn a_path_cannot_stand_in_for_a_hash() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    let words = Entry::Words(Message {
        id: MessageId(2),
        delivery: Delivery::Immediate,
        text: "x".into(),
        files: vec![FileRef {
            sha256: "../secret".into(),
            size: 1,
            mime: "image/png".into(),
            name: "x".into(),
        }],
        speaker: None,
    });
    let recorded = session.record(words).await;
    assert!(
        matches!(recorded, Err(StoreError::Damaged { .. })),
        "{recorded:?}"
    );
}

/// Let a tool return a file, or repeat one from `from`.
async fn returned(
    session: &mut Session<SessionStore>,
    tool: &str,
    file: Attachment,
    from: Vec<SourceRef>,
) -> SourceRef {
    let (files, hold) = session.files().unwrap().put(vec![file]).await.unwrap();
    let source = result_of(session, tool, files, from, "[a file]").await;
    hold.commit();
    source
}

async fn result_of(
    session: &mut Session<SessionStore>,
    tool: &str,
    files: Vec<FileRef>,
    from: Vec<SourceRef>,
    text: &str,
) -> SourceRef {
    let id = format!("call-{}", session.read().len());
    let call = Block::Call {
        id: id.clone(),
        item_id: None,
        tool: tool.into(),
        args: Json("{}".into()),
    };
    let answer = Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![call],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    };
    session.record(answer).await.unwrap();
    let result = Entry::ToolResult {
        id,
        text: text.into(),
        how: How::Done,
        view: 0..usize::MAX,
        from,
        gaps: vec![],
        repeats: vec![],
        files,
    };
    let item = session.record(result).await.unwrap();
    session.line_source(&item, 0)
}

fn returned_files(db: &Sessions, name: &str) -> Vec<String> {
    let items = db.history(&key(name)).unwrap().into_iter();
    items
        .filter_map(|item| match item.event {
            Entry::ToolResult { files, .. } => Some(files),
            _ => None,
        })
        .flatten()
        .map(|file| file.name)
        .collect()
}

#[tokio::test]
async fn a_file_of_a_result_is_kept_like_any_other_and_falls_with_what_it_repeats() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    let plan = say(&mut session, "The plan.", attachment("plan.pdf", PDF)).await;
    let again = attachment("plan.pdf", PDF);
    returned(&mut session, "look_back", again, vec![plan.clone()]).await;
    returned(&mut session, "read", attachment("a.png", PNG), vec![]).await;
    assert_eq!(returned_files(&db, "main"), ["plan.pdf", "a.png"]);
    let last = session.items().unwrap().last().unwrap().seq;
    db.fork(&key("main"), last, "fork").await.unwrap();
    let backup = db.backup_journals().unwrap();

    session
        .purge_withdrawals(std::slice::from_ref(&plan))
        .await
        .unwrap();
    // A result that comes only now finds its source gone.
    let late = attachment("plan.pdf", PDF);
    returned(&mut session, "look_back", late, vec![plan.clone()]).await;
    drop(session);
    assert_eq!(returned_files(&db, "main"), ["a.png"]);
    assert_eq!(returned_files(&db, "fork"), ["a.png"]);
    let mut session = resume(&db, "main").await;
    session
        .purge_withdrawals(std::slice::from_ref(&plan))
        .await
        .unwrap();
    let picture = kept(root.path());
    assert_eq!(picture.len(), 1, "{picture:?}");

    let dest = tempfile::tempdir().unwrap();
    let restored = Sessions::at(dest.path());
    restored
        .restore_journals(backup, &[plan.id].into_iter().collect())
        .unwrap();
    assert_eq!(returned_files(&restored, "fork"), ["a.png"]);
    assert_eq!(kept(dest.path()), picture);
}

#[tokio::test]
async fn a_withdrawn_result_takes_its_file_and_every_copy_with_it() {
    let root = tempfile::tempdir().unwrap();
    let db = Sessions::at(root.path());
    let mut session = create(&db, "main").await;
    let plan = returned(&mut session, "read", attachment("plan.pdf", PDF), vec![]).await;
    let again = attachment("plan.pdf", PDF);
    returned(&mut session, "look_back", again, vec![plan.clone()]).await;
    returned(&mut session, "read", attachment("a.png", PNG), vec![]).await;
    let last = session.items().unwrap().last().unwrap().seq;
    db.fork(&key("main"), last, "fork").await.unwrap();
    assert_eq!(kept(root.path()).len(), 2);

    session.purge_withdrawals(&[plan]).await.unwrap();
    // The open session and the journals on disk agree.
    let named = session.items().unwrap().iter().any(
        |item| matches!(&item.event, Entry::ToolResult { files, .. } if files.iter().any(|file| file.name == "plan.pdf")),
    );
    assert!(!named);
    for name in ["main", "fork"] {
        assert_eq!(returned_files(&db, name), ["a.png"], "{name}");
    }
    assert_eq!(kept(root.path()).len(), 1);
    let backup = serde_json::to_string(&db.backup_journals().unwrap()).unwrap();
    assert!(!backup.contains(&STANDARD.encode(PDF)));
}
