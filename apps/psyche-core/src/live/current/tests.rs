// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_cognition::mind::recall::MemoryView;
use psys_outlets::{Store, outlets::Outlet};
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

struct Scene {
    db: Sessions,
    seat: Arc<FileSeat>,
}

impl Scene {
    fn new(dir: &std::path::Path) -> Self {
        Self {
            db: Sessions::at(dir),
            seat: Arc::new(FileSeat::open(dir.join("engines.json")).unwrap()),
        }
    }

    fn key(&self, name: &str) -> SessionKey {
        SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: name.into(),
        }
    }

    /// A new process: only the journals carry over.
    fn plug(&self) -> CurrentTalk {
        CurrentTalk {
            engine: super::super::memory_engine(
                self.seat.clone(),
                Arc::new(self.db.clone()),
                Arc::new(MemoryView::default()),
                "fixture".into(),
            ),
            db: self.db.clone(),
            seat: self.seat.clone(),
        }
    }

    async fn talk(&self, key: &SessionKey, items: Vec<Entry>) -> Session<impl Store> {
        let (gate, store) = (crate::hands::gate(), self.db.create(key).unwrap());
        let mut session = Session::open(key.clone(), RunId(1), &gate, store)
            .await
            .unwrap();
        session.record_batch(items).await.unwrap();
        session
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
    let scene = Scene::new(dir.path());
    let (key, plug) = (scene.key("talk"), scene.plug());
    let mut items = vec![super::super::talks::opening(&key)];
    items.extend(said(1, ROSES));
    items.push(ended());
    let mut session = scene.talk(&key, items).await;

    // Another conversation of the same person can use it. This one still
    // shows it, on every message and not only after a restart.
    let other = scene.key("other");
    drop(scene.db.create(&other).unwrap());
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
    let scene = Scene::new(dir.path());
    let (before, now) = (scene.key("before"), scene.key("now"));
    // Longer than one note shows, so a rest is left over.
    let words = format!("{ROSES} {}", "It rained for most of the week. ".repeat(200));
    let mut items = vec![super::super::talks::opening(&before)];
    items.extend(said(1, &words));
    items.extend(shell(&"drwxr-xr-x@ roses grow by the gate\n".repeat(100)));
    items.push(ended());
    scene.talk(&before, items).await;

    let mut items = vec![super::super::talks::opening(&now)];
    items.extend(said(1, "Where do the roses grow?"));
    let mut session = scene.talk(&now, items).await;
    let first = notes(&scene.plug(), &now).await;
    assert_eq!(first.len(), 1);
    assert!(first[0].text.contains(ROSES), "{first:?}");
    assert!(!first[0].text.contains("drwxr"), "{first:?}");
    let recorded = first.iter().cloned();
    let recorded = recorded.map(|note| Entry::Note("moirai.heard".into(), note));
    session.record_batch(recorded.collect()).await.unwrap();
    assert_eq!(notes(&scene.plug(), &now).await, []);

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
    assert_eq!(notes(&scene.plug(), &now).await, first);
}

#[tokio::test]
async fn an_active_summary_is_never_recalled_beside_its_originals() {
    let dir = tempfile::tempdir().unwrap();
    let scene = Scene::new(dir.path());
    let key = scene.key("talk");
    let mut items = vec![super::super::talks::opening(&key)];
    items.extend(said(1, ROSES));
    items.push(ended());
    let mut session = scene.talk(&key, items).await;
    session
        .record(Entry::Shortened(Shortened {
            cut: 4,
            summary: "Where the roses grow was settled: the gardener agreed.".into(),
            from: vec![],
            notes: vec![],
            views: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            marked: false,
        }))
        .await
        .unwrap();
    // The summary answers the question too, but the request shows it already.
    let note = heard(&scene.plug(), &key).await;
    assert!(note.contains(ROSES), "{note}");
    assert!(!note.contains("gardener"), "{note}");
}

#[tokio::test]
async fn recall_stops_at_its_budget_and_the_rest_waits_for_the_next_message() {
    const MEMORIES: u64 = 8;
    let dir = tempfile::tempdir().unwrap();
    let scene = Scene::new(dir.path());
    let (before, now) = (scene.key("before"), scene.key("now"));
    let mut items = vec![super::super::talks::opening(&before)];
    for n in 1..=MEMORIES {
        let text = format!(
            "Bed {n}: the roses grow here. {}",
            "Rain fell. ".repeat(110)
        );
        items.extend(said(n, &text));
    }
    items.push(ended());
    scene.talk(&before, items).await;
    let items = vec![super::super::talks::opening(&now)];
    let mut session = scene.talk(&now, items).await;
    let beds = |notes: &[Note]| -> Vec<u64> {
        let shown = |n: &u64| {
            let bed = format!("Bed {n}:");
            notes.iter().any(|note| note.text.contains(&bed))
        };
        (1..=MEMORIES).filter(shown).collect()
    };

    // Only the budget keeps anything out: with more room all of it fits.
    let mut roomy = scene.plug();
    roomy.engine = roomy.engine.with_heard_chars(Heard::MAX_CHARS);
    let all = notes(&roomy, &now).await;
    assert_eq!(beds(&all).len() as u64, MEMORIES, "{all:?}");

    let first = notes(&scene.plug(), &now).await;
    let size: usize = first.iter().map(|n| n.text.chars().count()).sum();
    assert!(size <= Mind::HEARD_CHARS, "{size}");
    let told = beds(&first);
    assert!(
        !told.is_empty() && (told.len() as u64) < MEMORIES,
        "{told:?}"
    );

    let recorded = first.into_iter();
    let recorded = recorded.map(|note| Entry::Note("moirai.heard".into(), note));
    session.record_batch(recorded.collect()).await.unwrap();
    let next = beds(&notes(&scene.plug(), &now).await);
    assert!(next.iter().any(|n| !told.contains(n)), "{told:?} {next:?}");
}
