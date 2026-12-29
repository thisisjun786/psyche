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
        },
        Entry::ChildStarted(ChildStarted {
            call_id: "c".into(),
            child: SessionKey {
                name: "child".into(),
                ..key()
            },
            grant: grant.clone(),
            carry: None,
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
        }),
    ]
}

#[tokio::test]
async fn free_text_round_trips_with_only_the_hidden_span_changed() {
    for format in [Format::Messages, Format::Responses] {
        for &plain in TEXTS {
            for inserted in ["", "violet meadow", r"vio\u006cet meadow"] {
                let folder = Folder::new("free-text");
                let db = Sessions::at(&folder.0).with_hidden(vec!["violet meadow".into()]);
                let mut s = start_format(&db, format)
                    .await
                    .with_hidden(vec!["violet meadow".into()]);
                let before = s.items().unwrap().to_vec();
                let Entry::Opened(opening) = &before[0].event else {
                    panic!("opening")
                };
                let mut input = plain.to_owned();
                let mut expected = input.clone();
                input.insert_str(1, inserted);
                if !inserted.is_empty() {
                    expected.insert_str(1, psyche_masking::SECRET);
                }
                db.set_title(&key(), &input).unwrap();
                s.record_batch(events(format, &input, &opening.grant))
                    .await
                    .unwrap();
                drop(s);
                let db = Sessions::at(&folder.0);
                assert_eq!(
                    db.list(&key().owner).unwrap()[0].title.as_ref(),
                    Some(&expected)
                );
                let items = resume(&db, &key()).await.items().unwrap().to_vec();
                assert_eq!(
                    items[before.len()..]
                        .iter()
                        .map(|i| i.event.clone())
                        .collect::<Vec<_>>(),
                    events(format, &expected, &opening.grant),
                    "{format:?} {input:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn escaped_identifiers_refuse_only_a_match_and_backslashes_survive() {
    let folder = Folder::new("identifier");
    let db = Sessions::at(&folder.0).with_hidden(vec!["violet meadow".into()]);
    for name in [r#"{"x":1"#, "[unclosed", "\"words"] {
        db.create(&SessionKey {
            name: name.into(),
            ..key()
        })
        .unwrap();
    }
    assert!(
        db.create(&SessionKey {
            name: r"prefix vio\u006cet meadow".into(),
            ..key()
        })
        .is_err()
    );
    let s = start(&db).await.with_hidden(vec!["violet meadow".into()]);
    let slashes = "\\".repeat(8192);
    assert_eq!(s.stored_text(r"vio\u+06cet meadow"), r"vio\u+06cet meadow");
    assert_eq!(
        s.stored_text(&format!("{slashes} violet meadow {slashes}")),
        format!("{slashes} «redacted-secret» {slashes}")
    );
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
        psyche_record::mask_answer(&answer, &["violet meadow".into()]),
        Some((answer, vec![]))
    );
}
