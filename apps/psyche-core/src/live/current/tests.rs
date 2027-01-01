// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_cognition::mind::recall::MemoryView;
use psys_outlets::outlets::Outlet;
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Session;
use psys_types::*;

const ROSES: &str = "The roses grow by the west gate.";

fn said(id: u64, text: &str) -> [Entry; 2] {
    let id = MessageId(id);
    let words = Message {
        id,
        delivery: Delivery::Immediate,
        text: text.into(),
        files: vec![],
        speaker: None,
    };
    [Entry::Words(words), Entry::Placed(id)]
}

fn ended() -> Entry {
    Entry::Ended {
        why: "Answer".into(),
        answer: None,
    }
}

async fn heard(plug: &CurrentTalk, key: &SessionKey) -> String {
    let notes = notes(plug, key).await;
    notes.into_iter().map(|n| n.text).collect()
}

async fn notes(plug: &CurrentTalk, key: &SessionKey) -> Vec<Note> {
    let now = psys_model::Clock::now(&crate::live::Wall);
    let cx = Cx {
        now,
        deadline: At(now.0 + Heard::LIMIT_MS),
        cancel: Cancel::default(),
        utc_offset_min: None,
    };
    let input = HeardIn {
        owner: key.owner.clone(),
        session: key.name.clone(),
        words: "Where do the roses grow?".into(),
    };
    Plug::<Heard>::at(plug, &input, &cx).await.unwrap()
}

#[tokio::test]
async fn words_return_only_once_the_conversation_no_longer_holds_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let seat = Arc::new(FileSeat::open(dir.path().join("engines.json")).unwrap());
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "talk".into(),
    };
    let plug = CurrentTalk {
        engine: super::super::memory_engine(
            seat.clone(),
            Arc::new(db.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        ),
        db: db.clone(),
        seat,
    };
    let gate = crate::hands::gate();
    let mut session = Session::open(key.clone(), RunId(1), &gate, db.create(&key).unwrap())
        .await
        .unwrap();
    let mut items = vec![super::super::talks::opening(&key)];
    items.extend(said(1, ROSES));
    items.push(ended());
    session.record_batch(items).await.unwrap();

    // Another conversation of the same person can use it. This one still
    // shows it, on every message and not only after a restart.
    let other = SessionKey {
        name: "other".into(),
        ..key.clone()
    };
    drop(db.create(&other).unwrap());
    assert!(heard(&plug, &other).await.contains(ROSES));
    for _ in 0..2 {
        assert_eq!(heard(&plug, &key).await, "");
    }

    session
        .record(Entry::Shortened(Shortened {
            cut: 4,
            summary: "They talked about the garden.".into(),
            from: vec![],
            notes: vec![],
            views: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            marked: false,
        }))
        .await
        .unwrap();
    assert!(heard(&plug, &key).await.contains(ROSES));
}

fn shell(text: &str) -> [Entry; 2] {
    let call = Block::Call {
        id: "ls".into(),
        tool: "shell".into(),
        args: Json("{}".into()),
        item_id: None,
    };
    let answer = Answer {
        blocks: vec![call],
        end: Some(Stop::Calls),
        native_stop: None,
    };
    [
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer,
        },
        Entry::ToolResult {
            id: "ls".into(),
            text: text.into(),
            how: How::Done,
            from: vec![],
            view: 0..text.len(),
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    ]
}

#[tokio::test]
async fn an_earlier_conversation_is_told_once_and_without_its_tool_output() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let seat = Arc::new(FileSeat::open(dir.path().join("engines.json")).unwrap());
    let key = |name: &str| SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: name.into(),
    };
    // A new process: only the journals carry over.
    let plug = || CurrentTalk {
        engine: super::super::memory_engine(
            seat.clone(),
            Arc::new(db.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        ),
        db: db.clone(),
        seat: seat.clone(),
    };
    let gate = crate::hands::gate();
    let (before, now) = (key("before"), key("now"));
    let mut session = Session::open(before.clone(), RunId(1), &gate, db.create(&before).unwrap())
        .await
        .unwrap();
    // Longer than one note shows, so a rest is left over.
    let words = format!("{ROSES} {}", "It rained for most of the week. ".repeat(200));
    let mut items = vec![super::super::talks::opening(&before)];
    items.extend(said(1, &words));
    items.extend(shell(&"drwxr-xr-x@ roses grow by the gate\n".repeat(100)));
    items.push(ended());
    session.record_batch(items).await.unwrap();

    let mut session = Session::open(now.clone(), RunId(1), &gate, db.create(&now).unwrap())
        .await
        .unwrap();
    let mut items = vec![super::super::talks::opening(&now)];
    items.extend(said(1, "Where do the roses grow?"));
    session.record_batch(items).await.unwrap();
    let first = notes(&plug(), &now).await;
    assert_eq!(first.len(), 1);
    assert!(first[0].text.contains(ROSES), "{first:?}");
    assert!(!first[0].text.contains("drwxr"), "{first:?}");
    let recorded = first.iter().cloned();
    let recorded = recorded.map(|note| Entry::Note("moirai.heard".into(), note));
    session.record_batch(recorded.collect()).await.unwrap();
    assert_eq!(notes(&plug(), &now).await, []);

    let cut = session.items().unwrap().last().unwrap().seq;
    session
        .record(Entry::Shortened(Shortened {
            marked: false,
            cut,
            summary: "They talked about the garden.".into(),
            from: vec![],
            notes: vec![],
            views: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
        }))
        .await
        .unwrap();
    assert_eq!(notes(&plug(), &now).await, first);
}
