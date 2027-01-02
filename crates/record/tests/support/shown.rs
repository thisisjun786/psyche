// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn said(id: u64, text: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        text: text.into(),
        delivery: Delivery::Immediate,
        files: vec![],
        speaker: None,
    })
}

fn answer(text: &str, end: Option<Stop>) -> Entry {
    Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end,
            native_stop: None,
        },
    }
}

/// The text of each shown line, resolved through the identities `Past` uses.
async fn texts(db: &Sessions, key: &SessionKey) -> Vec<String> {
    let mut lines = std::collections::HashMap::new();
    for (source, _) in db.ended(&key.owner).await.unwrap() {
        for line in db
            .stretch(&key.owner, &source)
            .await
            .unwrap()
            .unwrap()
            .lines
        {
            if let What::Said { text, .. } | What::Did { text, .. } = line.what {
                lines.insert(line.source, text);
            }
        }
    }
    db.shown(key)
        .unwrap()
        .lines
        .into_iter()
        .filter_map(|(source, range)| Some(lines.get(&source)?[range].to_owned()))
        .collect()
}

#[tokio::test]
async fn only_lines_the_next_request_still_holds_are_shown() {
    let folder = Folder::new("shown");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    // The handoff at item 10 covers everything through item 8.
    let shown = db.shown(&key()).unwrap();
    assert!(shown.lines.is_empty() && shown.notes.is_empty());
    drop(s);

    let gate = Gate::new(Box::new(Deny));
    s = Session::open(key(), RunId(4), &gate, db.resume(&key()).unwrap())
        .await
        .unwrap();
    s.record_batch(vec![
        said(2, "later words"),
        Entry::Placed(MessageId(2)),
        note("fresh", 3, Seen::ModelOnly),
        answer("cut short", None),
        answer("whole", Some(Stop::Done)),
        Entry::Ended {
            why: "done".into(),
            answer: None,
        },
    ])
    .await
    .unwrap();
    assert_eq!(texts(&db, &key()).await, ["later words", "whole"]);
    let notes = db.shown(&key()).unwrap().notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].0.as_str(), &*notes[0].1.text),
        ("context", "fresh")
    );

    // Words that arrived before a cut but were sent after it are still shown.
    let words = s.items().unwrap().last().unwrap().seq + 1;
    s.record_batch(vec![
        said(3, "queued"),
        Entry::Shortened(Shortened {
            cut: words,
            summary: "again".into(),
            from: vec![source(3)],
            notes: vec![Note {
                text: "carried".into(),
                from: vec![source(3)],
                seen: Seen::ModelOnly,
            }],
            views: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            marked: false,
        }),
        Entry::Placed(MessageId(3)),
        Entry::Ended {
            why: "done".into(),
            answer: None,
        },
    ])
    .await
    .unwrap();
    let shown = db.shown(&key()).unwrap();
    assert_eq!(shown.lines.len(), 1);
    assert!(shown.lines[0].0.id.ends_with(&format!("/{words}/0")));
    assert_eq!(shown.notes[0].1.text, "carried");
}

#[tokio::test]
async fn a_fork_shows_inherited_lines_under_their_original_identity() {
    let folder = Folder::new("shown-fork");
    let db = Sessions::at(&folder.0);
    let mut s = start_format(&db, Format::Messages).await;
    s.record_batch(vec![
        said(2, "before the fork"),
        Entry::Placed(MessageId(2)),
        answer("reply", Some(Stop::Done)),
        Entry::Ended {
            why: "done".into(),
            answer: None,
        },
    ])
    .await
    .unwrap();
    let last = s.items().unwrap().last().unwrap().seq;
    let copy = db.fork(&key(), last, "copy").await.unwrap();
    assert_eq!(
        db.shown(&copy).unwrap().lines,
        db.shown(&key()).unwrap().lines
    );
    assert_eq!(texts(&db, &copy).await, ["before the fork", "reply"]);
}

#[tokio::test]
async fn a_delegated_task_is_not_something_the_person_said() {
    let folder = Folder::new("delegated-past");
    let db = Sessions::at(&folder.0);
    let _parent = start(&db).await;
    let before = db.ended(&key().owner).await.unwrap();
    assert_eq!(before.len(), 1);
    let child = SessionKey {
        name: "child".into(),
        ..key()
    };
    let gate = Gate::new(Box::new(Deny));
    let mut s = Session::open(child.clone(), RunId(1), &gate, db.create(&child).unwrap())
        .await
        .unwrap();
    let mut opening = settings(Format::Messages);
    opening.affinity = child;
    opening.parent = Some(ChildFirst {
        parent: key(),
        call_id: "call".into(),
        grant: opening.grant.clone(),
    });
    write_conversation(&mut s, opening).await;
    assert_eq!(db.ended(&key().owner).await.unwrap(), before);
}

async fn greeting(db: &Sessions) -> Session<SessionStore> {
    let gate = Gate::new(Box::new(Deny));
    let mut s = Session::open(key(), RunId(1), &gate, db.create(&key()).unwrap())
        .await
        .unwrap();
    s.record(Entry::Opened(Box::new(settings(Format::Messages))))
        .await
        .unwrap();
    say(&mut s, 1, "Hello.").await;
    s
}

#[tokio::test]
async fn a_cancelled_follow_up_is_neither_shown_nor_remembered() {
    let folder = Folder::new("unsent");
    let db = Sessions::at(&folder.0);
    let mut s = greeting(&db).await;
    s.record(Entry::Words(Message {
        id: MessageId(2),
        delivery: Delivery::FollowUp,
        text: "waiting".into(),
        files: vec![],
        speaker: None,
    }))
    .await
    .unwrap();
    assert_eq!(db.shown(&key()).unwrap().lines.len(), 2);
    s.record(Entry::Ended {
        why: "stopped".into(),
        answer: None,
    })
    .await
    .unwrap();
    drop(s);
    assert_eq!(db.shown(&key()).unwrap().lines.len(), 1);
    assert_eq!(super::said(&past_lines(&db, &key().name).await), ["Hello."]);
    // A reader that cached both arrivals must see a new revision.
    let owner = &key().owner;
    let mut old = db.ended(owner).await.unwrap()[0].0.clone();
    old.revision = 1;
    assert!(db.stretch(owner, &old).await.unwrap().is_none());
}

#[tokio::test]
async fn withdrawal_starts_when_the_agent_received_the_words() {
    let folder = Folder::new("placed-echo");
    let db = Sessions::at(&folder.0);
    let mut s = greeting(&db).await;
    let queued = s.record(said(2, "My cabin is Pavo.")).await.unwrap();
    reply(&mut s, "Hello back.").await;
    s.record(Entry::Placed(MessageId(2))).await.unwrap();
    reply(&mut s, "Enjoy Pavo.").await;
    finish(&mut s).await;
    let source = s.line_source(&queued, 0);
    s.record(Entry::Withdrawn { source }).await.unwrap();
    assert_eq!(
        super::said(&past_lines(&db, &key().name).await),
        ["Hello.", "Hello back."]
    );
}

#[tokio::test]
async fn a_failed_attempt_does_not_taint_replies_after_a_clean_handoff() {
    for end in [None, Some(Stop::CutOff), Some(Stop::Refused)] {
        let folder = Folder::new("failed-before-handoff");
        let db = Sessions::at(&folder.0);
        let mut s = greeting(&db).await;
        let original = s.record(said(2, "My cabin is Pavo.")).await.unwrap();
        let source = s.line_source(&original, 0);
        s.record(Entry::Placed(MessageId(2))).await.unwrap();
        // A failed stream is empty. Other incomplete answers can contain
        // a fragment that must itself disappear with the original.
        let blocks = match end {
            None => vec![],
            Some(_) => vec![Block::Text("Pavo".into())],
        };
        s.record(Entry::Answer {
            request: 8,
            attempt: 1,
            answer: Answer {
                blocks,
                end,
                native_stop: None,
            },
        })
        .await
        .unwrap();
        s.record(Entry::Withdrawn { source }).await.unwrap();
        hand_off(&mut s).await;
        say(&mut s, 3, "Tea?").await;
        reply(&mut s, "Ginger.").await;
        finish(&mut s).await;
        assert_eq!(
            super::said(&past_lines(&db, &key().name).await),
            ["Hello.", "Tea?", "Ginger."]
        );
    }
}
