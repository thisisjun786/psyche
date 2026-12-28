// SPDX-License-Identifier: MIT
use super::*;

fn said(id: u64, text: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        text: text.into(),
        delivery: Delivery::Immediate,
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
