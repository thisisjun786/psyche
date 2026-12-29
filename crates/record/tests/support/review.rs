// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[tokio::test]
async fn refusal_masking_preserves_provider_bytes_and_visible_history() {
    let folder = Folder::new("refusal-mask");
    let db = Sessions::at(&folder.0);
    let hidden = vec!["violet meadow".into()];
    let mut s = start_format(&db, Format::Responses)
        .await
        .with_hidden(hidden.clone());
    let key_shape = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
    let text = format!("Cannot show violet meadow or {key_shape}.");
    let expected = s.stored_text(&text);
    assert!(!expected.contains("violet") && !expected.contains(&key_shape));
    let answer = |value: &str| Answer {
        blocks: vec![Block::Opaque {
            provider: Format::Responses.name().into(),
            model: "m".into(),
            raw: Json(format!(
                r#"{{ "type":"message","role":"assistant","content":[{{"type":"refusal","refusal": "{value}"}}], "n":1.00 }}"#
            )),
        }],
        end: Some(Stop::Refused),
        native_stop: None,
    };
    assert_eq!(
        psyche_record::mask_answer(&answer(&text), &hidden),
        Some((answer(&expected), vec![]))
    );
    s.record(Entry::Answer {
        request: 9,
        attempt: 1,
        answer: answer(&text),
    })
    .await
    .unwrap();
    drop(s);
    let bytes = fs::read_to_string(folder.journal()).unwrap();
    assert!(!bytes.contains("violet") && !bytes.contains(&key_shape));
    let s = Session::open(
        key(),
        RunId(3),
        &Gate::new(Box::new(Deny)),
        db.resume(&key()).unwrap(),
    )
    .await
    .unwrap();
    assert!(
        matches!(&s.items().unwrap().last().unwrap().event,Entry::Answer{answer:a,..} if a==&answer(&expected))
    );
    assert_eq!(
        said(&past_lines(&db, &key().name).await).last().unwrap(),
        &expected
    );
}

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
    late_outcome(4, "late-revision").await;
}

#[tokio::test]
async fn review_recovery_run_cannot_claim_an_earlier_outcome() {
    late_outcome(5, "late-recovery").await;
}

async fn late_outcome(recovery: u64, tag: &str) {
    let folder = Folder::new(tag);
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let owner = &key().owner;
    let directory = &db;
    let open = |run| async move {
        Session::open(
            key(),
            RunId(run),
            &Gate::new(Box::new(Deny)),
            directory.resume(&key()).unwrap(),
        )
        .await
        .unwrap()
    };
    let mut s = open(4).await;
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
    let mut s = open(recovery).await;
    let late = s.record(result_entry()).await.unwrap();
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
    if recovery != 4 {
        let mut other = open(recovery).await;
        finish(&mut other).await;
        drop(other);
        let after_copy = db.fork(&key(), late.seq, "after").await.unwrap();
        let mut fork = Session::open(
            after_copy.clone(),
            RunId(4),
            &Gate::new(Box::new(Deny)),
            db.resume(&after_copy).unwrap(),
        )
        .await
        .unwrap();
        finish(&mut fork).await;
        let evidence = lines[1].source.clone();
        let occurrences = |db: Sessions, source: SourceRef| async move {
            let mut n = 0;
            for (id, _) in db.ended(&key().owner).await.unwrap() {
                let stretch = db.stretch(&key().owner, &id).await.unwrap().unwrap();
                for line in stretch.lines {
                    if line.source == source {
                        assert!(id.id.ends_with("/4"));
                        n += 1;
                    }
                }
            }
            n
        };
        assert_eq!(occurrences(db.clone(), evidence.clone()).await, 2);
        open(recovery)
            .await
            .record(Entry::Withdrawn {
                source: evidence.clone(),
            })
            .await
            .unwrap();
        assert_eq!(occurrences(db.clone(), evidence).await, 0);
    }
    // The agent chose that call after reading the words.
    copy.record(Entry::Withdrawn {
        source: lines[0].source.clone(),
    })
    .await
    .unwrap();
    for (id, _) in db.ended(owner).await.unwrap() {
        let lines = db.stretch(owner, &id).await.unwrap().unwrap().lines;
        assert!(!said(&lines).iter().any(|text| text == "shared words"));
        assert!(
            !lines
                .iter()
                .any(|l| matches!(&l.what, What::Did { text, .. } if text == "late evidence"))
        );
    }
}

#[tokio::test]
async fn review_recovered_result_waits_for_its_proposing_run_to_end() {
    let folder = Folder::new("later-end");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let gate = Gate::new(Box::new(Deny));
    let open = |run| Session::open(key(), RunId(run), &gate, db.resume(&key()).unwrap());
    let mut a = open(4).await.unwrap();
    a.record(Entry::Answer {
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
    })
    .await
    .unwrap();
    drop(a);
    let mut b = open(5).await.unwrap();
    b.record(Entry::ToolResult {
        id: "later".into(),
        text: "recovered".into(),
        view: 0..9,
        how: How::Done,
    })
    .await
    .unwrap();
    finish(&mut b).await;
    drop(b);
    let owner = &key().owner;
    let before = db.ended(owner).await.unwrap();
    assert_eq!(before.len(), 2);
    for (id, _) in &before {
        assert!(
            !db.stretch(owner, id)
                .await
                .unwrap()
                .unwrap()
                .lines
                .iter()
                .any(|l| matches!(&l.what,What::Did{text,..} if text=="recovered"))
        );
    }
    finish(&mut open(4).await.unwrap()).await;
    let after = db.ended(owner).await.unwrap();
    assert_eq!(after.len(), 3);
    let (id, _) = after.iter().find(|(id, _)| id.id.ends_with("/4")).unwrap();
    assert_eq!(id.revision, 1);
    let lines = db.stretch(owner, id).await.unwrap().unwrap().lines;
    assert_eq!(lines.len(), 1);
    assert!(matches!(&lines[0].what,What::Did{text,..} if text=="recovered"));
}

fn result_entry() -> Entry {
    Entry::LateTool {
        id: "later".into(),
        text: "late evidence".into(),
        view: 0..13,
        how: How::Done,
    }
}
