// SPDX-License-Identifier: MIT
use super::*;

#[tokio::test]
async fn review_refusal_is_visible_without_reasoning() {
    let folder = Folder::new("refusal");
    let db = Sessions::at(&folder.0);
    let mut s = start_format(&db, Format::Responses).await;
    let opaque = |raw: &str| Block::Opaque {
        provider: Format::Responses.name().into(),
        model: "model".into(),
        raw: Json(raw.into()),
    };
    s.record(Entry::Answer { request:9, attempt:1, answer:Answer {
        blocks:vec![
            opaque(r#"{"type":"reasoning","encrypted_content":"private"}"#),
            opaque(r#"{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"Cannot help."}]}"#)
        ], end:Some(Stop::Refused),native_stop:None,
    }}).await.unwrap();
    drop(s);
    let lines = past_lines(&db, &key().name).await;
    assert_eq!(said(&lines), ["original", "checking", "Cannot help."]);
    assert!(matches!(&db.history(&key()).unwrap().last().unwrap().event,
        Entry::Answer { answer, .. } if answer.blocks == [Block::Text("Cannot help.".into())]));
}

#[tokio::test]
async fn review_late_outcome_changes_only_the_original_stretch() {
    let folder = Folder::new("late-revision");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let owner = &key().owner;
    let open = || async {
        Session::open(
            key(),
            RunId(4),
            &Gate::new(Box::new(Deny)),
            db.resume(&key()).unwrap(),
        )
        .await
        .unwrap()
    };
    let mut s = open().await;
    let cut = say(&mut s, 2, "shared words").await;
    s.record_batch(vec![
        Entry::Answer {
            request: 9,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    id: "later".into(),
                    tool: "read".into(),
                    args: Json("{}".into()),
                    item_id: None,
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::Question {
            why: QuestionWhy::Permission,
            id: QuestionId(4),
            call_id: "later".into(),
            call: Call {
                act: Act {
                    id: 0,
                    rev: 0,
                    kind: Kind::Read,
                },
                tool: "read".into(),
                args: "{}".into(),
            },
        },
        Entry::QuestionClosed {
            id: QuestionId(4),
            yes: true,
        },
        Entry::Pending { id: "later".into() },
    ])
    .await
    .unwrap();
    let end = s
        .record_at(
            At(20),
            Entry::Ended {
                why: "done".into(),
                answer: None,
            },
        )
        .await
        .unwrap();
    drop(s);
    let initial = db.ended(owner).await.unwrap();
    assert_eq!(initial.len(), 2);
    let old = &initial[1].0;
    let original = db.stretch(owner, old).await.unwrap().unwrap();
    assert_eq!(said(&original.lines), ["shared words"]);
    // Fork at the last settled cut of the same run. A Pending cut is not publishable.
    assert!(db.fork(&key(), end.seq, "open").await.is_err());
    let fork = db.fork(&key(), cut, "copy").await.unwrap();
    let mut copy = Session::open(
        fork.clone(),
        RunId(4),
        &Gate::new(Box::new(Deny)),
        db.resume(&fork).unwrap(),
    )
    .await
    .unwrap();
    finish(&mut copy).await;
    let before = db.ended(owner).await.unwrap();
    let mut s = open().await;
    s.record(result_entry()).await.unwrap();
    drop(s);
    let db = Sessions::at(&folder.0);
    assert!(db.stretch(owner, old).await.unwrap().is_none());
    let after = db.ended(owner).await.unwrap();
    assert_eq!(after.len(), 3);
    assert_eq!(before[0], after[0]);
    assert_eq!(before[2], after[2]);
    assert_eq!(after[1].0.id, old.id);
    assert_eq!(after[1].0.revision, old.revision + 1);
    let lines = db.stretch(owner, &after[1].0).await.unwrap().unwrap().lines;
    assert_eq!(lines[0], original.lines[0]);
    assert!(matches!(&lines[1].what, What::Did{text,..} if text=="late evidence"));
    copy.record(Entry::Withdrawn {
        source: lines[0].source.clone(),
    })
    .await
    .unwrap();
    let mut outcomes = 0;
    for (id, _) in db.ended(owner).await.unwrap() {
        let lines = db.stretch(owner, &id).await.unwrap().unwrap().lines;
        assert!(!said(&lines).iter().any(|text| text == "shared words"));
        outcomes += lines
            .iter()
            .filter(|l| matches!(&l.what,What::Did{text,..} if text=="late evidence"))
            .count();
    }
    assert_eq!(outcomes, 1);
}

fn result_entry() -> Entry {
    Entry::LateTool {
        id: "later".into(),
        text: "late evidence".into(),
        view: 0..13,
        how: How::Done,
    }
}
