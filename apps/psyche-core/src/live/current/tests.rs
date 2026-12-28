// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_cognition::mind::recall::MemoryView;
use psyche_outlets::outlets::Outlet;
use psyche_record::Session;
use psyche_runtime::drive::seat::FileSeat;
use psyche_types::*;

const ROSES: &str = "The roses grow by the west gate.";

fn said(id: u64, text: &str) -> [Entry; 2] {
    let id = MessageId(id);
    let words = Message {
        id,
        delivery: Delivery::Immediate,
        text: text.into(),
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
    let now = psyche_model::Clock::now(&crate::live::Wall);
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
    let notes = Plug::<Heard>::at(plug, &input, &cx).await.unwrap();
    notes.into_iter().map(|n| n.text).collect()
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
        }))
        .await
        .unwrap();
    assert!(heard(&plug, &key).await.contains(ROSES));
}
