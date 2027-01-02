// SPDX-License-Identifier: AGPL-3.0-only
//! What every place for journals does the same way. `psys-session-journal-pg` runs
//! this as well.
use psys_outlets::{
    media::Attachment,
    past::{Past, What},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_session_journal::{Session, SessionStore, Sessions, Store, WITHDRAWN};
use psys_types::*;
use std::fmt::Write;

pub const OLD: &str = "the lilac plan";

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

pub fn owner() -> Owner {
    Owner::new("desk", "user", "agent").unwrap()
}

pub fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: owner(),
        name: name.into(),
    }
}

pub fn opening(affinity: SessionKey) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity,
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

pub async fn open(
    store: SessionStore,
    key: SessionKey,
    run: u64,
) -> Result<Session<SessionStore>, StoreError> {
    Session::open(key, RunId(run), &Gate::new(Box::new(Deny)), store).await
}

pub async fn create(db: &Sessions, key: SessionKey) -> Session<SessionStore> {
    let mut session = open(db.create(&key).unwrap(), key.clone(), 1)
        .await
        .unwrap();
    session.record_at(At(1), opening(key)).await.unwrap();
    session
}

/// One exchange: a question, an answer and, if given, a file with the question.
pub async fn exchange(
    session: &mut Session<SessionStore>,
    ask: &str,
    answer: &str,
    file: Option<&[u8]>,
) -> (u64, u64) {
    let mut files = vec![];
    let mut hold = None;
    if let Some(bytes) = file {
        let file: Attachment = psys_outlets::media::attach("plan.pdf", bytes).unwrap();
        let (saved, held) = session.files().unwrap().put(vec![file]).await.unwrap();
        (files, hold) = (saved, Some(held));
    }
    let next = session.read().len() as u64 + 1;
    let id = MessageId(next);
    let entries = vec![
        Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: ask.into(),
            files,
            speaker: None,
        }),
        Entry::Placed(id),
        Entry::Answer {
            request: next,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Text(answer.into())],
                end: Some(Stop::Done),
                native_stop: None,
            },
        },
        Entry::Ended {
            why: "done".into(),
            answer: Some(answer.into()),
        },
    ];
    let items = session
        .record_batch_at(At(next * 10), entries)
        .await
        .unwrap();
    if let Some(hold) = hold {
        hold.commit();
    }
    (items[0].seq, items[2].seq)
}

/// Everything that a reader can see of this owner.
pub async fn seen(db: &Sessions) -> String {
    let mut text = String::new();
    let out = &mut text;
    writeln!(out, "{:?}", db.list(&owner())).unwrap();
    writeln!(out, "{:?}", db.overview(&owner())).unwrap();
    for key in db.keys(&owner()).unwrap() {
        writeln!(out, "{:?}", db.history(&key)).unwrap();
        writeln!(out, "{:?}", db.folder(&key)).unwrap();
        writeln!(out, "{:?}", db.unfinished_exchange(&key)).unwrap();
        let entries = db.entries(&key).unwrap();
        writeln!(out, "{:?} {:?}", entries.items, entries.withdrawn).unwrap();
    }
    for (source, at) in db.ended(&owner()).await.unwrap() {
        let stretch = db.stretch(&owner(), &source).await.unwrap();
        writeln!(out, "{source:?} {at:?} {stretch:?}").unwrap();
    }
    text
}

fn sources(stretches: &[psys_outlets::past::Stretch], part: &str) -> Vec<SourceRef> {
    let lines = stretches.iter().flat_map(|stretch| &stretch.lines);
    lines
        .filter(|line| match &line.what {
            What::Said { text, .. } => text.contains(part),
            _ => false,
        })
        .map(|line| line.source.clone())
        .collect()
}

pub async fn past(db: &Sessions) -> Vec<psys_outlets::past::Stretch> {
    let mut found = Vec::new();
    for (source, _) in db.ended(&owner()).await.unwrap() {
        found.extend(db.stretch(&owner(), &source).await.unwrap());
    }
    found
}

/// Write, list, resume, fork and read back. Returns what a reader sees.
pub async fn story(db: &Sessions) -> String {
    let main = key("../日\n");
    assert!(db.resume(&main).is_err());
    let mut session = create(db, main.clone()).await;
    assert!(db.create(&main).is_err());
    assert!(db.held(&main).unwrap());
    let locked = open(db.resume(&main).unwrap(), main.clone(), 2).await;
    assert_eq!(locked.err(), Some(StoreError::Taken));
    let (_, answer) = exchange(
        &mut session,
        "tea or 커피? \"quoted\" \\ \u{1}",
        "tea",
        None,
    )
    .await;
    drop(session);
    assert!(!db.held(&main).unwrap());
    db.set_title(&main, "Tea").unwrap();
    assert!(db.set_title(&key("absent"), "x").is_err());

    // The next writer goes on where the last one ended, and the numbers match.
    let mut session = open(db.resume(&main).unwrap(), main.clone(), 2)
        .await
        .unwrap();
    assert!(!session.torn());
    exchange(&mut session, "and now?", "now cake", None).await;
    let fork = db.fork(&main, answer + 1, "fork").await.unwrap();
    assert_eq!(
        db.fork(&main, answer + 1, "fork").await.err(),
        Some(StoreError::Taken)
    );
    let mut copy = open(db.resume(&fork).unwrap(), fork, 3).await.unwrap();
    exchange(&mut copy, "in the fork", "yes", None).await;
    drop((session, copy));
    db.create(&key("empty")).unwrap();
    let other = SessionKey {
        owner: Owner::new("desk", "someone else", "agent").unwrap(),
        name: "fork".into(),
    };
    drop(create(db, other).await);
    seen(db).await
}

/// A writer that was replaced can add nothing.
pub async fn a_late_writer_is_refused(db: &Sessions) {
    let key = key("late");
    let store = db.create(&key).unwrap();
    let mut first = store.open(key.clone()).await.unwrap().writer;
    let line = [Json(r#"{"note":"one"}"#.into())];
    assert_eq!(store.append(&mut first, 0, &line).await, Ok(1));
    assert_eq!(
        store.append(&mut first, 0, &line).await,
        Err(StoreError::Taken)
    );
    let broken = [Json("{".into())];
    assert!(store.append(&mut first, 1, &broken).await.is_err());
    let opened = store.open(key).await.unwrap();
    assert_eq!(opened.lines, line);
    let mut second = opened.writer;
    assert_eq!(
        store.append(&mut first, 1, &line).await,
        Err(StoreError::Taken)
    );
    assert_eq!(store.append(&mut second, 1, &line).await, Ok(2));
}

/// Delete single messages. The structure stays, no reader finds the words, and a
/// writer that is open goes on.
pub async fn clearing(db: &Sessions, holds: impl Fn(&str) -> bool) {
    let main = key("main");
    let mut session = create(db, main.clone()).await;
    let (ask, answer) = exchange(&mut session, OLD, "It is violet.", Some(b"%PDF-1.7 lilac")).await;
    let (_, last) = exchange(&mut session, "keep this", "kept", None).await;
    db.fork(&main, last + 1, "fork").await.unwrap();
    let before = past(db).await;
    let quoted = [sources(&before, OLD), sources(&before, "It is violet.")].concat();
    let stays = sources(&before, "keep this");
    assert_eq!((quoted.len(), stays.len()), (2, 1), "{before:?}");
    let all = [&quoted[..], &stays[..]].concat();
    assert_eq!(db.gone(&owner(), &all).await.unwrap(), []);
    // An engine recalled the words in another conversation, which shortened since.
    let mut other = create(db, key("recalled")).await;
    let (_, last) = exchange(&mut other, "what was it?", "I know.", None).await;
    let note = |text: &str, from: &[SourceRef]| Note {
        text: text.into(),
        from: from.to_vec(),
        seen: Seen::ModelOnly,
    };
    let (recalled, unrelated) = (note(OLD, &quoted), note("a fern", &stays));
    for note in [&recalled, &unrelated] {
        let entry = Entry::Note("moirai.heard".into(), note.clone());
        other.record_at(At(90), entry).await.unwrap();
    }
    let shortened = Shortened {
        views: vec![],
        cut: last,
        summary: "a question".into(),
        from: vec![],
        notes: vec![recalled, unrelated],
        anchors: Anchors::default(),
        reason: "manual".into(),
        marked: true,
    };
    let entry = Entry::Shortened(shortened);
    other.record_at(At(91), entry).await.unwrap();
    drop(other);
    let count = db.entries(&main).unwrap().items.len();
    assert!(holds(OLD) && holds("It is violet."));

    // An attempt to open it again fails and does not stand in the way.
    let again = db.resume(&main).unwrap();
    assert!(open(again, main.clone(), 5).await.is_err());
    let cleared = db.clear(&main, &[ask, answer, 1, 999]).unwrap();
    assert_eq!(cleared, [ask, answer]);
    // The open session has the words until it asks, and then no more.
    let holds_old =
        |session: &Session<SessionStore>| format!("{:?}", session.items()).contains(OLD);
    assert!(holds_old(&session));
    assert!(session.take_edits().await.unwrap());
    assert!(!holds_old(&session) && !session.take_edits().await.unwrap());
    assert_eq!(db.clear(&main, &[ask, answer]).unwrap(), cleared);

    // The ID and revision of a quotation tell that its original went, at once.
    assert_eq!(db.gone(&owner(), &all).await.unwrap(), quoted);
    assert!(!holds(OLD) && !holds("It is violet."), "no copy stays");
    // The next request of that conversation is built from these entries.
    let other = open(db.resume(&key("recalled")).unwrap(), key("recalled"), 9)
        .await
        .unwrap();
    let held = format!("{:?}", other.items().unwrap());
    assert!(!held.contains(OLD) && held.matches("a fern").count() == 2);
    drop(other);
    for name in ["main", "fork"] {
        let entries = db.entries(&key(name)).unwrap();
        assert_eq!(entries.items.len(), count, "{name}");
        let history = db.history(&key(name)).unwrap();
        let words = history.iter().filter_map(|item| match &item.event {
            Entry::Words(m) => Some((m.text.as_str(), m.files.len())),
            _ => None,
        });
        assert_eq!(
            words.collect::<Vec<_>>(),
            [(WITHDRAWN, 0), ("keep this", 0)]
        );
    }
    let after = past(db).await;
    let text = format!("{after:?}");
    assert!(!text.contains(OLD) && !text.contains("violet") && !text.contains(WITHDRAWN));
    assert_eq!(sources(&after, "keep this"), stays);
    let about = db.overview(&owner()).unwrap();
    assert!(
        about
            .iter()
            .filter(|o| o.info.key.name != "recalled")
            .all(|o| o.about.as_deref() == Some("keep this"))
    );

    exchange(&mut session, "go on", "gladly", None).await;
    drop(session);
    let session = open(db.resume(&main).unwrap(), main, 9).await.unwrap();
    assert!(!session.read().iter().any(|line| line.0.contains(OLD)));
    assert_eq!(
        past(db).await.len(),
        2,
        "one run of each conversation, offered by its own session"
    );
}

/// A confirmed withdrawal reaches every copy, and waits for a writer.
pub async fn withdrawing(db: &Sessions, files: impl Fn() -> usize) {
    let main = key("main");
    let mut session = create(db, main.clone()).await;
    let (ask, _) = exchange(
        &mut session,
        OLD,
        "Noted: the lilac plan.",
        Some(b"%PDF-1.7 x"),
    )
    .await;
    let source = session.line_source(&session.items().unwrap()[1], 0);
    assert_eq!(ask, 2);
    let fork = db.fork(&main, 5, "fork").await.unwrap();
    let live = open(db.resume(&fork).unwrap(), fork.clone(), 5)
        .await
        .unwrap();
    assert_eq!(files(), 1);
    let fallen = std::slice::from_ref(&source);
    assert_eq!(
        session.purge_withdrawals(fallen).await,
        Err(StoreError::Taken)
    );
    assert_eq!(files(), 1);
    drop((live, session));
    let mut session = open(db.resume(&main).unwrap(), main.clone(), 6)
        .await
        .unwrap();
    session.purge_withdrawals(fallen).await.unwrap();
    exchange(&mut session, "next", "fine", None).await;
    drop(session);
    for key in [main, fork] {
        let text = format!("{:?}", db.history(&key).unwrap());
        assert!(!text.contains("lilac"), "{text}");
    }
    assert_eq!(files(), 0);
}
