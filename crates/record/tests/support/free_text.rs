// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const TEXTS: &[&str] = &[
    "[package]\nname = \"psyche\"\nversion = \"1.0\"\n",
    "[2026-12-26 10:00:01] INFO started\n[2026-12-26 10:00:02] INFO ready\n",
    "{ color: red; }\nbody { margin: 0 }\n",
    "{\"a\":1}\n{\"a\":2}\n",
    "\"hello\" she said\n",
    "{\"a\":[1,2,3",
    "[docs](https://example.org): read it\n",
    "[1] first\n[2] second\n",
    "{ path = 'C:\\\\new\\\\table' }\n",
    "hello\n",
];

fn events(format: Format, text: &str, grant: &ChildGrant) -> Vec<Entry> {
    let visible = match format {
        Format::Messages => Block::Text(text.into()),
        Format::Responses => Block::Opaque {
            provider: format.name().into(),
            model: "model".into(),
            raw: Json(serde_json::json!({
                "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
            }).to_string()),
        },
    };
    let call = |id: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: "read".into(),
        args: Json("{}".into()),
    };
    vec![
        Entry::Words(Message {
            id: MessageId(2),
            text: text.into(),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: None,
        }),
        note(text, 3, Seen::Everyone),
        Entry::Answer {
            request: 9,
            attempt: 1,
            answer: Answer {
                blocks: vec![visible, call("t"), call("c")],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::ToolResult {
            id: "t".into(),
            text: text.into(),
            how: How::Done,
            view: 0..0,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
        Entry::ChildStarted(ChildStarted {
            call_id: "c".into(),
            child: SessionKey {
                name: "child".into(),
                ..key()
            },
            grant: grant.clone(),
            carry: None,
            route: None,
            brief: Some(text.into()),
        }),
        Entry::ChildSettled(ChildSettled {
            call_id: "c".into(),
            how: ChildHow::Done,
            result: text.into(),
        }),
        Entry::PlugFailed {
            plug: "test".into(),
            outlet: "open".into(),
            why: text.into(),
        },
        Entry::RebuildProgress {
            target: 8,
            upto: 4,
            summary: text.into(),
            from: vec![],
        },
        Entry::Shortened(Shortened {
            cut: 8,
            summary: text.into(),
            reason: text.into(),
            from: vec![],
            notes: vec![],
            views: vec![],
            anchors: Anchors::default(),
            marked: false,
        }),
    ]
}

#[tokio::test]
async fn free_text_round_trips_unchanged() {
    for format in [Format::Messages, Format::Responses] {
        for &plain in TEXTS {
            for inserted in ["", "violet meadow", r"vio\u006cet meadow"] {
                let folder = Folder::new("free-text");
                let db = Sessions::at(&folder.0);
                let mut s = start_format(&db, format).await;
                let before = s.items().unwrap().to_vec();
                let Entry::Opened(opening) = &before[0].event else {
                    panic!("opening")
                };
                let mut input = plain.to_owned();
                input.insert_str(1, inserted);
                db.set_title(&key(), &input).unwrap();
                s.record_batch(events(format, &input, &opening.grant))
                    .await
                    .unwrap();
                drop(s);
                assert_eq!(
                    db.list(&key().owner).unwrap()[0].title.as_ref(),
                    Some(&input)
                );
                let items = resume(&db, &key()).await.items().unwrap().to_vec();
                assert_eq!(
                    items[before.len()..]
                        .iter()
                        .map(|i| i.event.clone())
                        .collect::<Vec<_>>(),
                    events(format, &input, &opening.grant),
                    "{format:?} {input:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_title_says_whether_a_model_worded_it_and_keeps_every_letter() {
    let folder = Folder::new("titles");
    let db = Sessions::at(&folder.0);
    drop(start(&db).await);
    let key = key();
    let texts = TEXTS.iter().copied().map(str::to_owned);
    let marks = ["Plum\u{1}generated", "Plum\u{1}chosen", "\u{1}generated"].map(str::to_owned);
    for text in texts.chain(marks) {
        for generated in [false, true] {
            if generated {
                db.set_generated_title(&key, &text).unwrap();
            } else {
                db.set_title(&key, &text).unwrap();
            }
            assert_eq!(db.title(&key).unwrap().as_ref(), Some(&text));
            assert_eq!(db.title_is_generated(&key).unwrap(), generated, "{text:?}");
            assert_eq!(db.list(&key.owner).unwrap()[0].title.as_ref(), Some(&text));
        }
    }
    db.set_title(&key, "").unwrap();
    assert_eq!(db.title(&key).unwrap(), None);
}

#[tokio::test]
async fn identifiers_and_backslashes_survive() {
    let folder = Folder::new("identifier");
    let db = Sessions::at(&folder.0);
    for name in [r#"{"x":1"#, "[unclosed", "\"words", "violet meadow"] {
        db.create(&SessionKey {
            name: name.into(),
            ..key()
        })
        .unwrap();
    }
    let mut s = start(&db).await;
    let slashes = "\\".repeat(8192);
    let text = format!(r"{slashes} vio\u006cet meadow {slashes}");
    let entry = note(&text, 3, Seen::Everyone);
    assert_eq!(s.record(entry.clone()).await.unwrap().event, entry);
    let args = r#"{"a":"{\"x\":1"}"#;
    let answer = Answer {
        blocks: vec![Block::Call {
            id: "[open".into(),
            item_id: None,
            tool: "read".into(),
            args: Json(args.into()),
        }],
        end: Some(Stop::Calls),
        native_stop: None,
    };
    assert_eq!(
        psys_session_journal::mask_answer(&answer),
        Some((answer, vec![]))
    );
}
