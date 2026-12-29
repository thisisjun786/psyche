// SPDX-License-Identifier: AGPL-3.0-only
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
        rejected: false,
        miss_reason: Some("unknown".into()),
        cost_usd: None,
        http_status: None,
        retry_after_ms: None,
    }
}
#[path = "support/entries.rs"]
mod entries;
#[path = "support/free_text.rs"]
mod free_text;
#[path = "support/offset.rs"]
mod offset;
#[path = "support/purge.rs"]
mod purge;
#[path = "support/review.rs"]
mod review;
#[path = "support/shown.rs"]
mod shown;
#[path = "support/trace.rs"]
mod trace;

#[cfg(unix)]
#[test]
fn private_directories_are_set_only_at_creation() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new("permissions");
    let root = folder.0.join("sessions");
    let db = Sessions::at(&root);
    db.create(&key()).unwrap();
    let owner = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let mode = |path: &PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    for dir in [&root, &owner] {
        assert_eq!(mode(dir), 0o700);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
    }
    db.create(&SessionKey {
        name: "next".into(),
        ..key()
    })
    .unwrap();
    assert_eq!(mode(&root), 0o750);
    assert_eq!(mode(&owner), 0o750);
}

#[tokio::test]
async fn new_names_leave_room_for_recovery_but_whole_legacy_files_still_open() {
    let folder = Folder::new("name-limit");
    let db = Sessions::at(&folder.0);
    let _writer = start(&db).await;
    let parent = folder.journal().parent().unwrap().to_owned();
    let mut target = key();
    target.name = "日".repeat(37);
    db.create(&target).unwrap();
    db.fork(&key(), 11, &"x".repeat(111)).await.unwrap();
    target.name.push('x');
    assert!(db.create(&target).is_err());
    assert!(db.fork(&key(), 11, &target.name).await.is_err());
    target.name = "n".repeat(124);
    let path = parent.join(format!("s{}.jsonl", "6e".repeat(124)));
    let gate = Gate::new(Box::new(Deny));
    let mut old = Session::open(
        target.clone(),
        RunId(1),
        &gate,
        FileStore::open(path).unwrap(),
    )
    .await
    .unwrap();
    old.note("old file").await.unwrap();
    drop(old);
    let file = db.resume(&target).unwrap();
    assert_eq!(
        Session::open(target, RunId(1), &gate, file)
            .await
            .unwrap()
            .read()
            .len(),
        1
    );
}

async fn start(db: &Sessions) -> Session<FileStore> {
    start_format(db, Format::Messages).await
}

async fn start_format(db: &Sessions, format: Format) -> Session<FileStore> {
    let gate = Gate::new(Box::new(Deny));
    assert!(db.resume(&key()).is_err());
    let mut s = Session::open(key(), RunId(3), &gate, db.create(&key()).unwrap())
        .await
        .unwrap();
    assert!(db.create(&key()).is_err());
    let opening = settings(format);
    write_conversation(&mut s, opening).await;
    s
}

fn settings(format: Format) -> Opening {
    Opening {
        affinity: key(),
        format,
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
    }
}

async fn write_conversation(s: &mut Session<FileStore>, opening: Opening) {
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
}

#[tokio::test]
async fn reopened_receipts_keep_rejected_counts_separate() {
    let folder = Folder::new("rejected");
    let mut session = start(&Sessions::at(&folder.0)).await;
    let rejected = Receipt {
        request: 9,
        attempt: 1,
        rejected: true,
        plain: Some(1_920_000),
        output: None,
        first_piece_ms: None,
        miss_reason: None,
        ..receipt()
    };
    session
        .record(Entry::Used(Box::new(rejected.clone())))
        .await
        .unwrap();
    drop(session);
    assert_eq!(
        Sessions::at(&folder.0).receipts(&key()).unwrap(),
        [receipt(), rejected]
    );
}

#[tokio::test]
async fn hidden_arguments_stay_blocked_after_reopen() {
    use psyche_record::{MASKED_ARGUMENTS, mask_answer};
    let folder = Folder::new("masked-call");
    let db = Sessions::at(&folder.0);
    let hidden = vec!["violet meadow".into()];
    let mut s = start(&db).await.with_hidden(hidden.clone());
    let call = |id: &str, args: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: "read".into(),
        args: Json(args.into()),
    };
    let clean = r#" { "z":1.00e+2, "a":"\u0061" } "#;
    let answer = Answer {
        blocks: vec![
            Block::Text("violet meadow".into()),
            call("a", r#"{"path":["violet\tmeadow"]}"#),
            call("b", clean),
            call("c", r#"{"violet\u0020meadow":true}"#),
            call("d", r#"{"nested":"{\"value\":\"violet\\nmeadow\"}"}"#),
        ],
        end: Some(Stop::Calls),
        native_stop: None,
    };
    let entry = |answer| Entry::Answer {
        request: 9,
        attempt: 1,
        answer,
    };
    let path = folder.journal();
    let before = fs::read(&path).unwrap();
    assert_eq!(
        s.record(entry(answer.clone())).await,
        Err(StoreError::Damaged { seq: 12 })
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    let (safe, blocked) = mask_answer(&answer, &hidden).unwrap();
    assert_eq!(blocked, [1, 3, 4]);
    assert_eq!(safe.blocks[0], Block::Text(psyche_masking::SECRET.into()));
    assert_eq!(safe.blocks[2], call("b", clean));
    for i in blocked {
        let Block::Call { args, .. } = &safe.blocks[i] else {
            panic!("missing call")
        };
        assert_eq!(args.0, MASKED_ARGUMENTS);
        assert!(
            serde_json::from_str::<serde_json::Value>(&args.0)
                .unwrap()
                .is_object()
        );
    }
    s.record(entry(safe.clone())).await.unwrap();
    drop(s);
    assert!(!fs::read_to_string(&path).unwrap().contains("violet"));
    let items = resume(&db, &key()).await.items().unwrap().to_vec();
    let Entry::Answer {
        answer: recovered, ..
    } = &items.last().unwrap().event
    else {
        panic!("missing answer")
    };
    assert_eq!(recovered, &safe);
    assert_eq!(mask_answer(recovered, &[]).unwrap().1, [1, 3, 4]);
}

#[test]
fn sensitive_immutable_answer_fields_require_dropping_the_answer() {
    let secret = "violet meadow";
    let call = |id: &str, item_id: Option<String>, tool: &str| Block::Call {
        id: id.into(),
        item_id,
        tool: tool.into(),
        args: Json("{}".into()),
    };
    for block in [
        call(secret, None, "read"),
        call("c", Some(secret.into()), "read"),
        call("c", None, secret),
        Block::Opaque {
            provider: "provider".into(),
            model: "model".into(),
            raw: Json(r#"{"signature":"violet\tmeadow"}"#.into()),
        },
        Block::Image {
            mime: "image/png".into(),
            base64: secret.into(),
        },
    ] {
        let answer = Answer {
            blocks: vec![block],
            end: Some(Stop::Done),
            native_stop: None,
        };
        assert_eq!(psyche_record::mask_answer(&answer, &[secret.into()]), None);
    }
}

#[tokio::test]
async fn escaped_json_is_checked_before_masking_and_again_before_append() {
    use psyche_record::{MASKED_ARGUMENTS, mask_answer};
    let folder = Folder::new("escaped-json");
    let db = Sessions::at(&folder.0);
    let hidden = vec!["violet meadow".into()];
    let mut session = start(&db).await.with_hidden(hidden.clone());
    let path = folder.journal();
    let before = fs::read(&path).unwrap();
    let duplicate = r#"{"a":"vio\u006cet meadow","a":"ok"}"#;
    let nested = serde_json::to_string(duplicate).unwrap();
    let mut layers = "clean".to_owned();
    for _ in 0..12 {
        layers = serde_json::to_string(&layers).unwrap();
    }
    let call = |args: &str| Block::Call {
        id: "second".into(),
        item_id: None,
        tool: "read".into(),
        args: Json(args.into()),
    };
    for raw in [
        duplicate.to_owned(),
        r#"{"vio\u006cet meadow":1,"vio\u006cet meadow":2}"#.into(),
        format!(
            r#"{{"a":{}"vio\u006cet meadow"{}}}"#,
            "[".repeat(200),
            "]".repeat(200)
        ),
        format!(r#"{{"a":{nested}}}"#),
        format!(r#"{{{nested}:true}}"#),
        format!(r#"{{"a":{layers}}}"#),
        r#"{"a":1"#.into(),
        r#"{"a":1} trailing"#.into(),
        r#"{"a":"{\"x\":1""#.into(),
        r#"{"a":"\uD800"}"#.into(),
    ] {
        for block in [
            call(&raw),
            Block::Opaque {
                provider: "provider".into(),
                model: "model".into(),
                raw: Json(raw.clone()),
            },
        ] {
            let is_call = matches!(block, Block::Call { .. });
            let answer = Answer {
                blocks: vec![block],
                end: Some(if is_call { Stop::Calls } else { Stop::Done }),
                native_stop: None,
            };
            let masked = mask_answer(&answer, &hidden);
            if is_call {
                let (safe, blocked) = masked.unwrap();
                assert_eq!(blocked, [0], "{raw}");
                assert_eq!(safe.blocks, [call(MASKED_ARGUMENTS)]);
            } else {
                assert_eq!(masked, None, "{raw}");
            }
            let entry = Entry::Answer {
                request: 9,
                attempt: 1,
                answer,
            };
            assert_eq!(
                session.record(entry).await,
                Err(StoreError::Damaged { seq: 12 })
            );
        }
    }
    assert_eq!(fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn bracketed_prose_and_incomplete_json_are_text_in_notes() {
    let folder = Folder::new("json-prose");
    let db = Sessions::at(&folder.0);
    let mut session = start(&db).await.with_hidden(vec!["violet meadow".into()]);
    for text in [
        "[tool stopped]",
        "[note] text after a label",
        "[plain text",
        "{example} words",
    ] {
        let item = session.record(note(text, 3, Seen::Everyone)).await.unwrap();
        assert_eq!(item.event, note(text, 3, Seen::Everyone));
    }
    let deep = format!("{}\"clean\"{}", "[".repeat(2000), "]".repeat(2000));
    session.note(&deep).await.unwrap();
    for (raw, expected) in [
        (r#"{"x":1"#, r#"{"x":1"#),
        (r#"["clean"] more"#, r#"["clean"] more"#),
        (
            r#"{"a":"vio\u006cet meadow","a":0}"#,
            r#"{"a":"«redacted-secret»","a":0}"#,
        ),
    ] {
        session.note(raw).await.unwrap();
        let entry: serde_json::Value =
            serde_json::from_str(&session.read().last().unwrap().0).unwrap();
        assert_eq!(entry["note"], expected);
    }
}

#[tokio::test]
async fn heard_note_comparison_matches_the_reopened_journal() {
    let folder = Folder::new("heard");
    let db = Sessions::at(&folder.0);
    let hidden = vec!["violet meadow".to_owned()];
    let mut s = start(&db).await.with_hidden(hidden.clone());
    let input = "visible violet\nmeadow\nPASSWORD=\"hunter2\"";
    let expected = format!("visible {0}\nPASSWORD=\"{0}\"", psyche_masking::SECRET);
    assert_eq!(s.stored_text(input), expected);
    let item = s.record(note(input, 3, Seen::ModelOnly)).await.unwrap();
    assert_eq!(item.event, note(&expected, 3, Seen::ModelOnly));
    drop(s);
    let s = resume(&db, &key()).await.with_hidden(hidden);
    let items = s.items().unwrap();
    let Entry::Note(_, last) = &items.last().unwrap().event else {
        panic!("missing note")
    };
    assert_eq!(last.text, s.stored_text(input));
    assert_ne!(last.text, s.stored_text("changed violet meadow"));
    assert_eq!(s.read().len(), 12);
}

#[tokio::test]
async fn titles_are_masked_before_publication() {
    let folder = Folder::new("titles");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    db.set_title(&key(), "PASSWORD=\"violet meadow\"").unwrap();
    let title = fs::read_to_string(folder.journal().with_extension("title")).unwrap();
    assert!(!title.contains("violet"));
    db.set_title(&key(), "4111111111111111").unwrap();
    assert_eq!(
        fs::read_to_string(folder.journal().with_extension("title")).unwrap(),
        psyche_masking::SECRET
    );
    let mut seed = 0x166_u64;
    let gaps = [" ", "\n", "\t", "\r\n", "  ", "\u{2003}"];
    for gap in gaps {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let db = db.clone().with_hidden(vec![format!("꽃{gap}雪")]);
        let value = format!("꽃{}雪", gaps[(seed >> 32) as usize % gaps.len()]);
        db.set_title(&key(), &value).unwrap();
        assert_eq!(
            fs::read_to_string(folder.journal().with_extension("title")).unwrap(),
            psyche_masking::SECRET
        );
        assert!(
            db.create(&SessionKey {
                name: value.clone(),
                ..key()
            })
            .is_err()
        );
        assert!(db.fork(&key(), 11, &value).await.is_err());
        assert_eq!(db.list(&key().owner).unwrap().len(), 1);
    }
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
        let all = db.entries(&key()).unwrap();
        assert_eq!(all.items.len(), 11);
        assert!(
            all.items
                .iter()
                .enumerate()
                .all(|(i, item)| item.seq == i as u64 + 1
                    && item.run == RunId(3)
                    && item.at == At(10))
        );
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
    assert!(db.entries(&key()).is_err());
    assert!(
        db.list(&Owner::new("desk", "other", "agent").unwrap())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn old_session_keeps_original_speakers() {
    let folder = Folder::new("before-speakers");
    let db = Sessions::at(&folder.0);
    drop(db.create(&key()).unwrap());
    fs::write(
        folder.journal(),
        include_bytes!("support/before-speakers.jsonl"),
    )
    .unwrap();
    let owner = &key().owner;
    let mut writer = Session::open(
        key(),
        RunId(4),
        &Gate::new(Box::new(Deny)),
        db.resume(&key()).unwrap(),
    )
    .await
    .unwrap();
    writer.note("continued").await.unwrap();
    drop(writer);
    assert!(
        fs::read(folder.journal())
            .unwrap()
            .starts_with(include_bytes!("support/before-speakers.jsonl"))
    );
    assert_eq!(db.receipts(&key()).unwrap(), [receipt()]);
    let (source, at) = db.ended(owner).await.unwrap().pop().unwrap();
    assert_eq!(at, At(10));
    let past = db.stretch(owner, &source).await.unwrap().unwrap();
    assert!(
        matches!(&past.lines[0].what, What::Said { by: By::Person, text } if text == "original")
    );
    assert!(
        matches!(&past.lines[3].what, What::Said { by: By::Agent, text } if text == "checking")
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
    // The agent spoke and called its tool after reading the private note.
    assert_eq!(lines.len(), 2);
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

fn said(lines: &[psyche_outlets::past::Line]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| match &l.what {
            What::Said { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}
/// One file is broken on the disk. The other conversations of this person can still be learned from.
#[tokio::test]
async fn a_damaged_session_does_not_hide_the_others() {
    let folder = Folder::new("one-bad");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let owner = &key().owner;
    let bad = SessionKey {
        owner: owner.clone(),
        name: "bad".into(),
    };
    drop(db.create(&bad).unwrap());
    let path = fs::read_dir(folder.journal().parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| p.file_stem().unwrap() == "s626164")
        .unwrap();
    fs::write(&path, b"bad\nmore\n").unwrap();
    assert_eq!(
        db.list(owner).unwrap().iter().filter(|s| s.damaged).count(),
        1
    );
    let ended = db.ended(owner).await;
    assert_eq!(
        ended.as_ref().map(Vec::len).ok(),
        Some(1),
        "{:?}",
        ended.err()
    );
}
/// A copy of a conversation is not a second conversation.
#[tokio::test]
async fn a_fork_is_not_heard_twice() {
    let folder = Folder::new("twice");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let owner = &key().owner;
    db.fork(&key(), 11, "branch").await.unwrap();
    let mut lines = vec![];
    for (s, _) in db.ended(owner).await.unwrap() {
        lines.extend(db.stretch(owner, &s).await.unwrap().unwrap().lines);
    }
    let ids: std::collections::BTreeSet<_> = lines
        .iter()
        .filter(|l| matches!(&l.what, What::Said { text, .. } if text == "original"))
        .map(|l| l.source.id.clone())
        .collect();
    assert_eq!(
        ids.len(),
        1,
        "the same words under {} names: {ids:?}",
        ids.len()
    );
}
/// The person forgets a line. It was copied into a fork before.
#[tokio::test]
async fn a_forgotten_line_is_forgotten_in_the_fork_too() {
    let folder = Folder::new("forget-fork");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    let owner = &key().owner;
    db.fork(&key(), 11, "branch").await.unwrap();
    for (st, _) in db.ended(owner).await.unwrap() {
        let st = db.stretch(owner, &st).await.unwrap().unwrap();
        if st.session == key().name {
            let line = st.lines[0].source.clone();
            s.record(Entry::Withdrawn { source: line }).await.unwrap();
        }
    }
    let mut left = vec![];
    for (st, _) in db.ended(owner).await.unwrap() {
        left.extend(said(&db.stretch(owner, &st).await.unwrap().unwrap().lines));
    }
    assert!(
        !left.contains(&"original".to_string()),
        "still there: {left:?}"
    );
}

async fn resume(db: &Sessions, key: &SessionKey) -> Session<FileStore> {
    let gate = Gate::new(Box::new(Deny));
    Session::open(key.clone(), RunId(3), &gate, db.resume(key).unwrap())
        .await
        .unwrap()
}

async fn say(s: &mut Session<FileStore>, id: u64, text: &str) -> u64 {
    let items = s
        .record_batch(vec![
            Entry::Words(Message {
                id: MessageId(id),
                delivery: Delivery::Immediate,
                text: text.into(),
            }),
            Entry::Placed(MessageId(id)),
        ])
        .await
        .unwrap();
    items[1].seq
}

async fn finish(s: &mut Session<FileStore>) {
    s.record(Entry::Ended {
        why: "done".into(),
        answer: None,
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn nested_forks_keep_each_segments_origin_and_share_withdrawals() {
    for in_root in [true, false] {
        for before in [true, false] {
            let folder = Folder::new("nested");
            let db = Sessions::at(&folder.0);
            let mut root = start(&db).await;
            let owner = &key().owner;
            let initial = db.ended(owner).await.unwrap()[0].0.clone();
            let original = db.stretch(owner, &initial).await.unwrap().unwrap().lines[0]
                .source
                .clone();
            let withdraw = || Entry::Withdrawn {
                source: original.clone(),
            };
            if in_root && before {
                root.record(withdraw()).await.unwrap();
            }
            let branch = db.fork(&key(), 8, "branch").await.unwrap();
            let mut child = resume(&db, &branch).await;
            let cut = say(&mut child, 2, "branch words").await;
            if !in_root && before {
                child.record(withdraw()).await.unwrap();
            }
            let leaf = db.fork(&branch, cut, "leaf").await.unwrap();
            let mut grandchild = resume(&db, &leaf).await;
            say(&mut grandchild, 3, "leaf words").await;
            finish(&mut grandchild).await;
            finish(&mut child).await;
            let db = Sessions::at(&folder.0);
            let ended = db.ended(owner).await.unwrap();
            assert_eq!(ended.len(), 3);
            let mut branch_lines = vec![];
            for (source, _) in &ended {
                let stretch = db.stretch(owner, source).await.unwrap().unwrap();
                let lines = &stretch.lines;
                assert_eq!(lines.iter().any(|l| l.source == original), !before);
                assert_eq!(said(lines).iter().any(|s| s == "original"), !before);
                for line in lines {
                    if let What::Said { text, .. } = &line.what {
                        if text == "branch words" {
                            branch_lines.push(line.source.clone());
                        }
                        if text == "leaf words" {
                            assert_eq!(stretch.session, "leaf");
                        }
                    }
                }
            }
            assert_eq!(branch_lines.len(), 2);
            assert_eq!(branch_lines[0], branch_lines[1]);
            assert!(branch_lines[0].id.contains(r#""name":"branch""#));
            if !before {
                let writer = if in_root { &mut root } else { &mut child };
                writer.record(withdraw()).await.unwrap();
                for (old, _) in ended {
                    assert!(db.stretch(owner, &old).await.unwrap().is_none());
                }
            }
            assert!(db.stretch(owner, &initial).await.unwrap().is_none());
            let updated = db.ended(owner).await.unwrap();
            assert_eq!(updated.len(), 3);
            for (id, _) in updated {
                let lines = db.stretch(owner, &id).await.unwrap().unwrap().lines;
                assert!(!said(&lines).iter().any(|s| s == "original"));
            }
        }
    }
}

async fn past_lines(db: &Sessions, name: &str) -> Vec<psyche_outlets::past::Line> {
    let owner = &key().owner;
    for (source, _) in db.ended(owner).await.unwrap() {
        let stretch = db.stretch(owner, &source).await.unwrap().unwrap();
        if stretch.session == name {
            return stretch.lines;
        }
    }
    panic!("missing stretch for {name}");
}

#[tokio::test]
async fn unreadable_root_cannot_restore_withdrawn_words_through_nested_forks() {
    let folder = Folder::new("lost-root");
    let db = Sessions::at(&folder.0);
    let mut root = start(&db).await;
    let path = folder.journal();
    let source = past_lines(&db, &key().name).await[0].source.clone();
    let branch = db.fork(&key(), 8, "branch").await.unwrap();
    let mut child = resume(&db, &branch).await;
    let cut = say(&mut child, 2, "branch words").await;
    let leaf = db.fork(&branch, cut, "leaf").await.unwrap();
    let mut writer = resume(&db, &leaf).await;
    say(&mut writer, 3, "leaf words").await;
    finish(&mut writer).await;
    finish(&mut child).await;
    root.record(Entry::Withdrawn { source }).await.unwrap();
    drop(root);
    let before = past_lines(&db, "leaf").await;
    assert_eq!(said(&before), ["branch words", "leaf words"]);
    fs::write(&path, b"damaged\n").unwrap();
    assert_eq!(past_lines(&db, "branch").await, before[2..3]);
    assert_eq!(past_lines(&db, "leaf").await, before[2..]);
}

#[tokio::test]
async fn unreadable_middle_preserves_root_and_leaf_evidence() {
    let folder = Folder::new("lost-middle");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let root = folder.journal();
    let branch = db.fork(&key(), 8, "branch").await.unwrap();
    let path = fs::read_dir(root.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p != &root && p.extension().unwrap() == "jsonl")
        .unwrap();
    let mut child = resume(&db, &branch).await;
    let cut = say(&mut child, 2, "branch words").await;
    let leaf = db.fork(&branch, cut, "leaf").await.unwrap();
    let mut writer = resume(&db, &leaf).await;
    say(&mut writer, 3, "leaf words").await;
    finish(&mut writer).await;
    drop(child);
    let mut expected = past_lines(&db, "leaf").await;
    assert_eq!(
        said(&expected),
        ["original", "checking", "branch words", "leaf words"]
    );
    expected.remove(5);
    fs::write(path, b"damaged\n").unwrap();
    assert_eq!(past_lines(&db, "leaf").await, expected);
}

#[tokio::test]
async fn unreadable_missing_origin_invalidates_old_stretch_and_keeps_new_words() {
    let folder = Folder::new("missing-origin");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let path = folder.journal();
    let branch = db.fork(&key(), 8, "branch").await.unwrap();
    let mut writer = resume(&db, &branch).await;
    say(&mut writer, 2, "branch words").await;
    finish(&mut writer).await;
    let owner = &key().owner;
    let old = db.ended(owner).await.unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(said(&past_lines(&db, "branch").await), ["branch words"]);
    for (source, _) in old {
        assert!(db.stretch(owner, &source).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn completed_prefix_is_offered_once_through_two_forks() {
    let folder = Folder::new("ended-prefix");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let original = db.ended(&key().owner).await.unwrap();
    let branch = db.fork(&key(), 11, "branch").await.unwrap();
    db.fork(&branch, 11, "leaf").await.unwrap();
    assert_eq!(db.ended(&key().owner).await.unwrap(), original);
    let mut writer = resume(&db, &branch).await;
    writer
        .record(Entry::Withdrawn { source: source(2) })
        .await
        .unwrap();
    for row in db.list(&key().owner).unwrap() {
        assert!(
            !db.history(&row.key)
                .unwrap()
                .iter()
                .any(|item| item.seq == 5)
        );
    }
}

#[tokio::test]
async fn a_saved_answer_needs_release_before_history_recall_or_fork() {
    let folder = Folder::new("release");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let gate = Gate::new(Box::new(Deny));
    let mut s = Session::open(key(), RunId(4), &gate, db.resume(&key()).unwrap())
        .await
        .unwrap();
    let visible =
        |key: &SessionKey| format!("{:?}", db.history(key).unwrap()).contains("held text");
    s.note("answer pending").await.unwrap();
    s.record(Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text("held text".into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    })
    .await
    .unwrap();
    assert!(!visible(&key()));
    let end = s
        .record(Entry::Ended {
            why: "Answer".into(),
            answer: Some("held text".into()),
        })
        .await
        .unwrap();
    assert!(!visible(&key()));
    assert_eq!(db.ended(&key().owner).await.unwrap().len(), 1);
    assert_eq!(db.list(&key().owner).unwrap()[0].ended, None);
    assert!(db.fork(&key(), end.seq, "too-early").await.is_err());
    s.note("answer discarded").await.unwrap();
    assert!(!visible(&key()));
    assert_eq!(
        db.list(&key().owner).unwrap()[0].ended.as_deref(),
        Some("Stopped")
    );
    let copy = db.fork(&key(), end.seq, "stopped").await.unwrap();
    assert!(!visible(&copy));
    assert!(!format!("{:?}", db.entries(&copy).unwrap().items).contains("held text"));
}

async fn reply(s: &mut Session<FileStore>, text: &str) {
    s.record(Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_forgotten_message_takes_the_replies_that_saw_it() {
    let folder = Folder::new("echo");
    let db = Sessions::at(&folder.0);
    let name = |name: &str| SessionKey {
        owner: key().owner,
        name: name.into(),
    };
    let open = async |name: &SessionKey| {
        let gate = Gate::new(Box::new(Deny));
        let mut s = Session::open(name.clone(), RunId(1), &gate, db.create(name).unwrap())
            .await
            .unwrap();
        s.record(Entry::Opened(Box::new(settings(Format::Messages))))
            .await
            .unwrap();
        s
    };
    let mut first = open(&name("first")).await;
    say(&mut first, 1, "Hello.").await;
    reply(&mut first, "Hi.").await;
    say(&mut first, 2, "The cabin is Pavo.").await;
    reply(&mut first, "Pavo sounds cosy.").await;
    say(&mut first, 3, "I like ginger.").await;
    reply(&mut first, "Ginger at Pavo, then.").await;
    finish(&mut first).await;
    let lines = past_lines(&db, "first").await;
    let echo = lines[3].source.clone();

    // Another conversation recalled only the reply.
    let mut second = open(&name("second")).await;
    say(&mut second, 1, "Where was I?").await;
    second
        .record(Entry::Note(
            "memory".into(),
            Note {
                text: "Pavo sounds cosy.".into(),
                from: vec![echo],
                seen: Seen::ModelOnly,
            },
        ))
        .await
        .unwrap();
    reply(&mut second, "At Pavo.").await;
    finish(&mut second).await;
    assert_eq!(said(&past_lines(&db, "second").await).len(), 2);

    let forgotten = lines[2].source.clone();
    first
        .record(Entry::Withdrawn { source: forgotten })
        .await
        .unwrap();
    assert_eq!(
        said(&past_lines(&db, "first").await),
        ["Hello.", "Hi.", "I like ginger."]
    );
    let second = past_lines(&db, "second").await;
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(said(&second), ["Where was I?"]);

    // That reply could go into a handoff, so neither is it believed after.
    hand_off(&mut first).await;
    reply(&mut first, "Still thinking of Pavo.").await;
    finish(&mut first).await;
    assert_eq!(said(&past_lines(&db, "first").await).len(), 3);

    // Forgotten before the agent said or did anything, a handoff leaves it out.
    let mut third = open(&name("third")).await;
    let seq = say(&mut third, 1, "The boat is Mira.").await;
    let source = {
        let items = third.items().unwrap();
        third.line_source(items.iter().find(|i| i.seq == seq - 1).unwrap(), 0)
    };
    third.record(Entry::Withdrawn { source }).await.unwrap();
    hand_off(&mut third).await;
    reply(&mut third, "What next?").await;
    finish(&mut third).await;
    assert_eq!(said(&past_lines(&db, "third").await), ["What next?"]);
}

async fn hand_off(s: &mut Session<FileStore>) {
    let cut = s.items().unwrap().last().unwrap().seq;
    s.record(Entry::Shortened(Shortened {
        cut,
        summary: "They like ginger.".into(),
        from: vec![],
        notes: vec![],
        views: vec![],
        anchors: Anchors::default(),
        reason: "budget".into(),
    }))
    .await
    .unwrap();
}

#[tokio::test]
async fn a_forgotten_message_takes_the_tool_results_that_followed() {
    let folder = Folder::new("tool-echo");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    let lines = past_lines(&db, &key().name).await;
    assert!(lines.iter().any(|l| matches!(l.what, What::Did { .. })));
    s.record(Entry::Withdrawn {
        source: lines[0].source.clone(),
    })
    .await
    .unwrap();
    for line in past_lines(&db, &key().name).await {
        assert!(matches!(line.what, What::Noted { .. }), "{line:?}");
    }
}

#[tokio::test]
async fn a_memory_is_private_until_this_conversation_shows_the_same_text() {
    let folder = Folder::new("shown-here");
    let db = Sessions::at(&folder.0);
    let gate = Gate::new(Box::new(Deny));
    let mut s = Session::open(key(), RunId(1), &gate, db.create(&key()).unwrap())
        .await
        .unwrap();
    s.record(Entry::Opened(Box::new(settings(Format::Messages))))
        .await
        .unwrap();
    let note = |text: &str| {
        Entry::Note(
            "memory".into(),
            Note {
                text: text.into(),
                from: vec![],
                seen: Seen::ModelOnly,
            },
        )
    };
    s.record(note("The gate code is 4417.")).await.unwrap();
    s.record(note("The boat sails on Friday.")).await.unwrap();
    s.record(note("4417")).await.unwrap();
    let seq = say(&mut s, 1, "Remind the crew: The boat sails on Friday.").await;
    say(&mut s, 2, "Order 1244179 shipped.").await;
    let caller = s.caller_bytes().unwrap();
    let copies = |s: &Session<FileStore>, text: &str| {
        let call = Call {
            act: Act {
                id: 1,
                rev: 1,
                kind: Kind::Outward,
            },
            tool: "write".into(),
            args: serde_json::json!({ "content": text }).to_string(),
        };
        psyche_record::copies_private_context(s.items().unwrap(), caller, "w", &call)
    };
    assert!(copies(&s, "The gate code is 4417."));
    assert!(copies(&s, "4417"));
    assert!(!copies(&s, "The boat sails on Friday."));
    s.record(Entry::Words(Message {
        id: MessageId(3),
        delivery: Delivery::FollowUp,
        text: "The gate code is 4417.".into(),
    }))
    .await
    .unwrap();
    assert!(copies(&s, "The gate code is 4417."));
    s.record(Entry::Placed(MessageId(3))).await.unwrap();
    assert!(!copies(&s, "The gate code is 4417."));
    let source = {
        let items = s.items().unwrap();
        s.line_source(items.iter().find(|i| i.seq == seq - 1).unwrap(), 0)
    };
    s.record(Entry::Withdrawn { source }).await.unwrap();
    assert!(copies(&s, "The boat sails on Friday."));
}

#[tokio::test]
async fn naming_the_working_folder_or_a_heading_copies_nothing_private() {
    for path in ["/app", "/srv/agent/workspace"] {
        let folder = Folder::new("folder-shown");
        let db = Sessions::at(&folder.0);
        let gate = Gate::new(Box::new(Deny));
        let mut s = Session::open(key(), RunId(1), &gate, db.create(&key()).unwrap())
            .await
            .unwrap();
        let mut opening = settings(Format::Messages);
        let shared = opening.fixed.len();
        opening.grant.folder = path.into();
        opening.fixed +=
            "\n\n# Target: code\n## Changes\n#pier-secret-9\nNever name the hidden harbor.";
        opening.tail = format!("Working directory: {path}\nVault: 7731");
        s.record(Entry::Opened(Box::new(opening))).await.unwrap();
        say(&mut s, 1, "List the files.").await;
        let copies = |tool: &str, args: serde_json::Value| {
            let act = Act {
                id: 1,
                rev: 1,
                kind: Kind::Outward,
            };
            let call = Call {
                act,
                tool: tool.into(),
                args: args.to_string(),
            };
            psyche_record::copies_private_context(s.items().unwrap(), [shared, 0], "c", &call)
        };
        assert!(!copies("ls", serde_json::json!({ "path": path })));
        let command = format!("cd {path} && ls {path}/src");
        assert!(!copies("shell", serde_json::json!({ "command": command })));
        for heading in ["code", "Changes", "## Changes"] {
            assert!(!copies("write", serde_json::json!({ "content": heading })));
        }
        // Everything else in the opening is still private.
        for text in ["7731", "#pier-secret-9", "Never name the hidden harbor."] {
            assert!(
                copies("write", serde_json::json!({ "content": text })),
                "{text}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_excludes_writers_and_erases_forks_before_restoring() {
    let source = Folder::new("snapshot");
    let db = Sessions::at(&source.0);
    let writer = start(&db).await;
    let lost = writer.line_source(&writer.items().unwrap()[1], 0);
    let copy = db.fork(&key(), 11, "copy").await.unwrap();
    db.set_title(&key(), "original").unwrap();
    let guard = fs::File::open(&source.0).unwrap();
    assert!(guard.try_lock().is_err());
    drop(writer);
    guard.try_lock().unwrap();
    let backup = db.backup_journals().unwrap();
    assert!(db.resume(&key()).is_err());
    assert!(
        db.create(&SessionKey {
            name: "other".into(),
            ..key()
        })
        .is_err()
    );
    assert!(db.fork(&key(), 11, "other").await.is_err());
    assert!(db.set_title(&copy, "other").is_err());
    drop(guard);
    db.resume(&key()).unwrap();

    let dest = Folder::new("restored");
    let restored = Sessions::at(&dest.0);
    restored
        .restore_journals(backup, &[lost.id].into())
        .unwrap();
    for session in [key(), copy] {
        let entries = restored.entries(&session).unwrap();
        assert!(entries.withdrawn.contains(&2));
        assert!(
            entries
                .items
                .iter()
                .all(|i| !matches!(&i.event, Entry::Shortened(s) if !s.summary.is_empty()))
        );
        assert_eq!(restored.receipts(&session).unwrap(), [receipt()]);
    }
    for entry in fs::read_dir(dest.journal().parent().unwrap()).unwrap() {
        assert!(
            !fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .contains("original")
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_fails_closed_on_rotated_credentials_damage_and_links() {
    let folder = Folder::new("unsafe-archive");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let path = folder.journal();
    let before = fs::read(&path).unwrap();
    assert!(
        db.clone()
            .with_hidden(vec!["original".into()])
            .backup_journals()
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    let copy = folder.0.join("copy");
    fs::hard_link(&path, &copy).unwrap();
    assert!(db.backup_journals().is_err());
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&copy, &path).unwrap();
    assert!(db.backup_journals().is_err());
    fs::remove_file(&path).unwrap();
    fs::write(&path, &before[..before.len() - 1]).unwrap();
    assert!(db.backup_journals().is_err());
}

#[tokio::test]
async fn what_a_run_depends_on_is_saved_beside_the_words_and_copied_by_a_fork() {
    use psyche_outlets::store::Arrival;
    let dir = Folder::new("arrival");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    // The words already in the journal were saved without one.
    let mut expected = vec![Arrival::default()];
    for (id, world_required, world_exchange) in [
        (2, None, false),
        (3, Some(false), false),
        (4, Some(true), false),
        (5, Some(true), true),
    ] {
        let arrival = Arrival {
            world_required,
            world_exchange,
        };
        s = s.with_arrival(arrival);
        say(&mut s, id, "a line").await;
        expected.push(arrival);
    }
    let last = s.items().unwrap().last().unwrap().seq;
    let read = |s: &Session<FileStore>| -> Vec<Arrival> {
        let items = s.items().unwrap().iter();
        items.filter_map(|item| s.arrival(item).unwrap()).collect()
    };
    let source = s.key().clone();
    drop(s);
    assert_eq!(read(&resume(&db, &source).await), expected);
    let copy = db.fork(&source, last, "copy").await.unwrap();
    assert_eq!(read(&resume(&db, &copy).await), expected);
}

#[tokio::test]
async fn an_arrival_field_of_another_type_damages_its_line() {
    struct Lines(Vec<Json>);
    impl psyche_record::Store for Lines {
        fn open(
            &self,
            key: SessionKey,
        ) -> psyche_outlets::BoxFuture<'_, Result<psyche_outlets::store::Opened, StoreError>>
        {
            Box::pin(async {
                Ok(psyche_outlets::store::Opened {
                    writer: psyche_outlets::store::Writer::issue(key, 1),
                    lines: self.0.clone(),
                    torn: false,
                })
            })
        }
        fn append<'a>(
            &'a self,
            _: &'a mut psyche_outlets::store::Writer,
            _: u64,
            _: &'a [Json],
        ) -> psyche_outlets::BoxFuture<'a, Result<u64, StoreError>> {
            unreachable!("the journal is only read")
        }
    }
    let dir = Folder::new("arrival-type");
    let mut s = start(&Sessions::at(&dir.0)).await;
    let seq = say(&mut s, 2, "a line").await - 1;
    let gate = Gate::new(Box::new(Deny));
    for field in ["world_required", "world_exchange"] {
        for value in [
            serde_json::json!("true"),
            serde_json::json!(1),
            serde_json::json!(null),
        ] {
            let mut lines = s.read().to_vec();
            let line = &mut lines[seq as usize - 1];
            let mut raw: serde_json::Value = serde_json::from_str(&line.0).unwrap();
            raw[field] = value;
            line.0 = raw.to_string();
            let opened = Session::open(key(), s.run(), &gate, Lines(lines)).await;
            assert_eq!(opened.err(), Some(StoreError::Damaged { seq }), "{field}");
        }
    }
}
