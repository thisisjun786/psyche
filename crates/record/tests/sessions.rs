// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::{
    past::{By, Past, What},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session, Sessions};
use psyche_types::*;
use std::{env, fs, io::Write, path::PathBuf, process};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("sessions-{name}-{}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn journal(&self) -> PathBuf {
        let dir = fs::read_dir(&self.0)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|f| f.extension().unwrap() == "jsonl")
            .unwrap()
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "user", "agent").unwrap(),
        name: "../日\n".into(),
    }
}
fn source(revision: u64) -> SourceRef {
    SourceRef {
        id: "memory".into(),
        revision,
    }
}
fn note(text: &str, revision: u64, seen: Seen) -> Entry {
    Entry::Note(
        "context".into(),
        Note {
            text: text.into(),
            from: vec![source(revision)],
            seen,
        },
    )
}
fn receipt() -> Receipt {
    Receipt {
        request: 8,
        attempt: 2,
        model: "asked".into(),
        actual_model: Some("used".into()),
        format: Format::Messages,
        sent_ms: 1,
        first_piece_ms: None,
        ended_ms: 9,
        plain: Some(0),
        read: None,
        written: None,
        output: None,
        account: Some("fixture".into()),
        front: [4; 32],
        front_len: 9,
        reset: None,
        miss_reason: Some("unknown".into()),
    }
}
async fn start(db: &Sessions) -> Session<FileStore> {
    let gate = Gate::new(Box::new(Deny));
    assert!(db.resume(&key()).is_err());
    let mut s = Session::open(key(), RunId(3), &gate, db.create(&key()).unwrap())
        .await
        .unwrap();
    assert!(db.create(&key()).is_err());
    let opening = Opening {
        affinity: key(),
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
    s.record_batch_at(
        At(10),
        vec![
            Entry::Opened(Box::new(opening)),
            Entry::Words(Message {
                id: MessageId(1),
                text: "original".into(),
                delivery: Delivery::Immediate,
            }),
            Entry::Placed(MessageId(1)),
            note("private", 1, Seen::ModelOnly),
            note("visible", 2, Seen::Everyone),
            Entry::Used(Box::new(receipt())),
            Entry::Answer {
                request: 8,
                attempt: 2,
                answer: Answer {
                    blocks: vec![
                        Block::Text("checking".into()),
                        Block::Call {
                            id: "call".into(),
                            item_id: None,
                            tool: "read".into(),
                            args: Json("{ }".into()),
                        },
                    ],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
            Entry::ToolResult {
                id: "call".into(),
                text: "full output".into(),
                view: 0..4,
                how: How::Done,
            },
            Entry::RebuildProgress {
                target: 8,
                upto: 4,
                summary: "checkpoint".into(),
                from: vec![],
            },
            Entry::Shortened(Shortened {
                cut: 8,
                summary: "summary".into(),
                from: vec![source(1)],
                notes: vec![],
                views: vec![],
                anchors: Anchors::default(),
                reason: "budget".into(),
            }),
            Entry::Ended {
                why: "done".into(),
                answer: None,
            },
        ],
    )
    .await
    .unwrap();
    s
}

#[tokio::test]
async fn unlocked_reader_observes_only_complete_batches() {
    const CHILD: &str = "PSYCHE_READER_ROOT";
    if let Some(root) = env::var_os(CHILD) {
        let db = Sessions::at(root);
        let rows = db.list(&key().owner).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].damaged);
        assert_eq!(rows[0].title.as_deref(), Some("Review"));
        assert_eq!(rows[0].ended.as_deref(), Some("done"));
        assert_eq!(rows[0].started, Some(At(10)));
        assert_eq!(db.receipts(&key()).unwrap(), [receipt()]);
        let history = db.history(&key()).unwrap();
        assert_eq!(
            history.iter().map(|i| i.seq).collect::<Vec<_>>(),
            [2, 5, 7, 8]
        );
        let gate = Gate::new(Box::new(Deny));
        assert!(matches!(
            Session::open(key(), RunId(3), &gate, db.resume(&key()).unwrap()).await,
            Err(StoreError::Taken)
        ));
        process::exit(42)
    }
    let folder = Folder::new("read");
    let db = Sessions::at(&folder.0);
    let writer = start(&db).await;
    db.set_title(&key(), "Review").unwrap();
    let path = folder.journal();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"v\":1")
        .unwrap();
    let before = fs::read(&path).unwrap();
    let child = process::Command::new(env::current_exe().unwrap())
        .args(["--exact", "unlocked_reader_observes_only_complete_batches"])
        .env(CHILD, &folder.0)
        .status()
        .unwrap();
    assert_eq!(child.code(), Some(42));
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(writer);
    fs::write(&path, b"bad\nmore\n").unwrap();
    assert!(db.list(&key().owner).unwrap()[0].damaged);
    assert!(db.history(&key()).is_err());
    assert!(
        db.list(&Owner::new("desk", "other", "agent").unwrap())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn past_tracks_original_results_and_invalidates_only_matching_revisions() {
    let folder = Folder::new("past");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    let owner = &key().owner;
    let (old, at) = db.ended(owner).await.unwrap().pop().unwrap();
    assert_eq!(at, At(10));
    let past = db.stretch(owner, &old).await.unwrap().unwrap();
    let original = past.lines[0].source.clone();
    assert!(matches!(&past.lines[0].what,What::Said{by:By::Person,text} if text=="original"));
    assert!(matches!(&past.lines[1].what,What::Noted{text,..} if text=="private"));
    assert!(matches!(&past.lines[3].what,What::Said{by:By::Agent,text} if text=="checking"));
    assert!(
        matches!(&past.lines[4].what,What::Did{tool,args,how:How::Done,text} if tool=="read" && args.0=="{ }" && text=="full output")
    );
    s.record(Entry::Withdrawn { source: source(3) })
        .await
        .unwrap();
    assert_eq!(db.stretch(owner, &old).await.unwrap(), Some(past));
    s.record(Entry::Withdrawn { source: source(1) })
        .await
        .unwrap();
    assert!(db.stretch(owner, &old).await.unwrap().is_none());
    let new = db.ended(owner).await.unwrap()[0].0.clone();
    assert!(new.revision > old.revision);
    let lines = db.stretch(owner, &new).await.unwrap().unwrap().lines;
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0].source, original);
    assert!(matches!(&lines[1].what,What::Noted{text,..} if text=="visible"));
    s.record(Entry::Withdrawn { source: source(2) })
        .await
        .unwrap();
    assert_eq!(
        db.history(&key())
            .unwrap()
            .iter()
            .map(|i| i.seq)
            .collect::<Vec<_>>(),
        [2, 7, 8]
    );
}

#[tokio::test]
async fn fork_keeps_affinity_and_cut_positions_without_recovery_data() {
    let folder = Folder::new("fork");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    s.record(Entry::Withdrawn { source: source(1) })
        .await
        .unwrap();
    assert!(db.fork(&key(), 7, "partial").await.is_err());
    let fork = db.fork(&key(), 11, "branch").await.unwrap();
    assert!(db.fork(&key(), 11, "branch").await.is_err());
    let gate = Gate::new(Box::new(Deny));
    let child = Session::open(fork.clone(), RunId(4), &gate, db.resume(&fork).unwrap())
        .await
        .unwrap();
    let items = child.items().unwrap();
    assert!(matches!(&items[0].event,Entry::Opened(o) if o.affinity==key()));
    assert!(
        items
            .iter()
            .any(|i| i.seq == 10 && matches!(i.event, Entry::Shortened(_)))
    );
    assert!(
        items
            .iter()
            .any(|i| matches!(&i.event,Entry::Withdrawn{source:s} if *s==source(1)))
    );
    assert!(child.read().iter().all(|l| !l.0.contains("checkpoint")));
    assert_eq!(db.history(&fork).unwrap(), db.history(&key()).unwrap());
}

#[tokio::test]
async fn ended_runs_are_ordered_by_end_time_and_isolated_by_owner() {
    let folder = Folder::new("ordered");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let owner = &key().owner;
    let gate = Gate::new(Box::new(Deny));
    let mut s = Session::open(key(), RunId(4), &gate, db.resume(&key()).unwrap())
        .await
        .unwrap();
    let message=Block::Opaque{
        provider:Format::Responses.name().into(),model:"model".into(),
        raw:Json(r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"visible response"}]}"#.into()),
    };
    let reasoning = Block::Opaque {
        provider: Format::Responses.name().into(),
        model: "model".into(),
        raw: Json(r#"{"type":"reasoning","encrypted_content":"private"}"#.into()),
    };
    s.record_at(
        At(7),
        Entry::Answer {
            request: 9,
            attempt: 1,
            answer: Answer {
                blocks: vec![reasoning, message],
                end: Some(Stop::Done),
                native_stop: None,
            },
        },
    )
    .await
    .unwrap();
    assert_eq!(db.ended(owner).await.unwrap().len(), 1);
    assert_eq!(db.list(owner).unwrap()[0].ended, None);
    s.record_at(
        At(8),
        Entry::Ended {
            why: "stopped".into(),
            answer: None,
        },
    )
    .await
    .unwrap();
    let ended = db.ended(owner).await.unwrap();
    assert_eq!(
        ended.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [At(8), At(10)]
    );
    let first = &ended[0].0;
    let other = Owner::new("desk", "other", "agent").unwrap();
    assert_eq!(db.stretch(&other, first).await.unwrap(), None);
    let stretch = db.stretch(owner, first).await.unwrap().unwrap();
    assert_eq!(stretch.lines.len(), 1);
    assert!(
        matches!(&stretch.lines[0].what,What::Said{by:By::Agent,text} if text=="visible response")
    );
    assert!(matches!(&db.history(&key()).unwrap().last().unwrap().event,
        Entry::Answer{answer,..} if answer.blocks==[Block::Text("visible response".into())]));
}
