// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_session_journal::{SummaryId, SummaryPage};

fn shortened(cut: u64, text: &str) -> Entry {
    Entry::Shortened(Shortened {
        cut,
        summary: text.into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors::default(),
        reason: "budget".into(),
        views: vec![],
        marked: false,
    })
}

#[tokio::test]
async fn pages_follow_handoffs_then_placed_originals_across_a_fork() {
    let dir = Folder::new("trace");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let delayed = MessageId(22);
    s.record(Entry::Words(Message {
        id: delayed,
        delivery: Delivery::Immediate,
        text: "delayed".into(),
        files: vec![],
        speaker: None,
    }))
    .await
    .unwrap();
    let cut = say(&mut s, 2, "둘째").await;
    let tail = say(&mut s, 3, "tail").await;
    let second = s.record(shortened(cut, "two")).await.unwrap().seq;
    let end = s.record(Entry::Placed(delayed)).await.unwrap().seq;
    let third = s.record(shortened(end, "three")).await.unwrap().seq;
    let fork = db.fork(&key(), third, "copy").await.unwrap();
    drop(s);

    for journal in [key(), fork] {
        let entries = db.entries(&journal).unwrap();
        let trace = entries.summary_trace();
        let root = SummaryId::Recorded(third);
        assert_eq!(trace.latest().unwrap().id, root);
        let Some(SummaryPage::Summaries(first)) = trace.expand(root, 0, 1) else {
            panic!()
        };
        assert_eq!(first.len(), 1);
        assert_eq!(
            (first[0].id, first[0].cut, first[0].text.as_str()),
            (SummaryId::Recorded(second), cut, "two")
        );
        let Some(SummaryPage::Summaries(next)) = trace.expand(root, 1, usize::MAX) else {
            panic!()
        };
        assert_eq!(next.len(), 1);
        let Some(SummaryPage::Messages(last)) = trace.expand(next[0].id, 0, 10) else {
            panic!()
        };
        assert_eq!(
            last.iter().map(|i| i.seq).collect::<Vec<_>>(),
            [tail - 1, 12]
        );
        assert!(
            matches!(&last[1].event, Entry::Words(m) if m.id == delayed && m.text == "delayed")
        );

        let Some(SummaryPage::Summaries(children)) = trace.expand(first[0].id, 0, 2) else {
            panic!()
        };
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].id, SummaryId::Recorded(10));
        let Some(SummaryPage::Messages(added)) = trace.expand(children[1].id, 0, 2) else {
            panic!()
        };
        assert_eq!(added.len(), 1);
        assert!(matches!(&added[0].event, Entry::Words(m) if m.text == "둘째"));
        let leaf = children[0].id;
        let Some(SummaryPage::Messages(start)) = trace.expand(leaf, 0, 2) else {
            panic!()
        };
        assert_eq!(start.iter().map(|i| i.seq).collect::<Vec<_>>(), [2, 5]);
        let Some(SummaryPage::Messages(rest)) = trace.expand(leaf, 2, 8) else {
            panic!()
        };
        assert_eq!(rest.iter().map(|i| i.seq).collect::<Vec<_>>(), [7, 8]);
        assert!(matches!(&rest[1].event, Entry::ToolResult {text, ..} if text == "full output"));
        assert_eq!(
            trace.expand(leaf, usize::MAX, 1),
            Some(SummaryPage::Messages(vec![]))
        );
        assert_eq!(
            trace.expand(root, 0, 0),
            Some(SummaryPage::Summaries(vec![]))
        );
        assert_eq!(trace.expand(SummaryId::Recorded(cut), 0, 1), None);
    }
}

#[tokio::test]
async fn a_summary_cannot_advance_into_a_raw_gap_or_move_the_cursor_back() {
    let dir = Folder::new("trace-cut");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    s.note("raw gap").await.unwrap();
    for cut in [12, 7] {
        assert!(s.record(shortened(cut, "invalid")).await.is_err());
    }
    let next = say(&mut s, 2, "after").await;
    s.record(shortened(next, "valid")).await.unwrap();
}

#[tokio::test]
async fn a_crash_after_saving_a_summary_recovers_its_exact_cursor_or_neither() {
    const CHILD: &str = "PSYCHE_TRACE_WRITER";
    if let Some(path) = env::var_os(CHILD) {
        let db = Sessions::at(PathBuf::from(path));
        let mut s = start(&db).await;
        let cut = say(&mut s, 2, "committed").await;
        say(&mut s, 3, "still in the tail").await;
        s.record(shortened(cut, "saved")).await.unwrap();
        // No destructors, close protocol, cursor update or next turn.
        process::exit(71);
    }
    let dir = Folder::new("trace-crash");
    let status = process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "trace::a_crash_after_saving_a_summary_recovers_its_exact_cursor_or_neither",
        ])
        .env(CHILD, &dir.0)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(71));
    let db = Sessions::at(&dir.0);
    let path = dir.journal();
    let bytes = fs::read(&path).unwrap();
    for (torn, id, cut, text) in [(false, 16, 13, "saved"), (true, 10, 8, "summary")] {
        if torn {
            fs::write(&path, &bytes[..bytes.len() - 18]).unwrap();
        }
        let s = resume(&db, &key()).await;
        assert_eq!(s.torn(), torn);
        let entries = db.entries(&key()).unwrap();
        let trace = entries.summary_trace();
        let last = trace.latest().unwrap();
        assert_eq!(
            (last.id, last.cut, last.text.as_str()),
            (SummaryId::Recorded(id), cut, text)
        );
        assert_eq!(trace.expand(SummaryId::Recorded(16), 0, 1).is_some(), !torn);
        let tail: Vec<_> = s
            .items()
            .unwrap()
            .iter()
            .filter_map(|i| match &i.event {
                Entry::Placed(id) if i.seq > last.cut => Some(id.0),
                _ => None,
            })
            .collect();
        assert_eq!(tail, if torn { vec![2, 3] } else { vec![3] });
    }
}

#[tokio::test]
async fn withdrawn_words_cannot_return_through_an_older_handoff() {
    let dir = Folder::new("trace-withdrawn");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let cut = say(&mut s, 2, "remove this").await;
    let source = s.line_source(&s.items().unwrap()[11], 0);
    let stale = s
        .record(shortened(cut, "mentions remove this"))
        .await
        .unwrap()
        .seq;
    let copy = db.fork(&key(), stale, "copy").await.unwrap();
    s.record(Entry::Withdrawn { source }).await.unwrap();
    for journal in [key(), copy] {
        let trace = db.entries(&journal).unwrap().summary_trace();
        let latest = trace.latest().unwrap();
        assert_eq!(latest.cut, cut);
        assert!(latest.text.is_empty());
        assert!(trace.expand(SummaryId::Added(stale), 0, 1).is_none());
    }
    let rebuilt = s.record(shortened(cut, "clean")).await.unwrap().seq;
    let trace = db.entries(&key()).unwrap().summary_trace();
    assert_eq!(trace.latest().unwrap().text, "clean");
    let Some(SummaryPage::Messages(lines)) = trace.expand(SummaryId::Recorded(rebuilt), 0, 10)
    else {
        panic!()
    };
    assert_eq!(
        lines.iter().map(|i| i.seq).collect::<Vec<_>>(),
        [2, 5, 7, 8]
    );
}

#[tokio::test]
async fn a_fork_omitting_private_progress_keeps_a_replayable_summary_boundary() {
    let dir = Folder::new("trace-private");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let last_message = say(&mut s, 2, "included").await;
    let checkpoint = s
        .record(Entry::RebuildProgress {
            target: 10,
            upto: 8,
            summary: "private work".into(),
            from: vec![],
        })
        .await
        .unwrap()
        .seq;
    let through = s.record(shortened(checkpoint, "ready")).await.unwrap().seq;
    let copy = db.fork(&key(), through, "copy").await.unwrap();
    let entries = db.entries(&copy).unwrap();
    assert!(!entries.items.iter().any(|i| i.seq == checkpoint));
    let trace = entries.summary_trace();
    let latest = trace.latest().unwrap();
    assert_eq!(
        (latest.id, latest.cut),
        (SummaryId::Recorded(through), last_message)
    );
    assert_eq!(
        db.entries(&key())
            .unwrap()
            .summary_trace()
            .latest()
            .unwrap()
            .cut,
        checkpoint
    );
}

fn reply(blocks: Vec<Block>, end: Stop) -> Entry {
    Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks,
            end: Some(end),
            native_stop: None,
        },
    }
}

async fn call(s: &mut Session<SessionStore>, value: &str) -> Item {
    s.record(reply(
        vec![Block::Call {
            id: "call".into(),
            item_id: None,
            tool: "read".into(),
            args: Json(serde_json::json!({"value":value}).to_string()),
        }],
        Stop::Calls,
    ))
    .await
    .unwrap();
    s.record(Entry::ToolResult {
        id: "call".into(),
        text: "ok".into(),
        view: 0..2,
        how: How::Done,
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_unreadable_origin_cannot_supply_a_call_only_answer() {
    let dir = Folder::new("trace-missing");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let path = dir.journal();
    let result = call(&mut s, "private").await;
    let root = s
        .record(shortened(result.seq, "handoff"))
        .await
        .unwrap()
        .seq;
    let copy = db.fork(&key(), root, "copy").await.unwrap();
    drop(s);
    fs::remove_file(path).unwrap();
    let trace = db.entries(&copy).unwrap().summary_trace();
    assert!(trace.latest().unwrap().text.is_empty());
    assert!(trace.expand(SummaryId::Added(root), 0, 10).is_none());
    assert_eq!(
        trace.expand(SummaryId::Recorded(10), 0, 10),
        Some(SummaryPage::Messages(vec![]))
    );
}

#[tokio::test]
async fn withdrawing_one_execution_removes_its_arguments_without_hiding_reused_call_ids() {
    let dir = Folder::new("trace-execution");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let old = call(&mut s, "withdrawn").await;
    let new = call(&mut s, "kept").await;
    let root = s.record(shortened(new.seq, "handoff")).await.unwrap().seq;
    s.record(Entry::Withdrawn {
        source: s.line_source(&old, 0),
    })
    .await
    .unwrap();
    let trace = db.entries(&key()).unwrap().summary_trace();
    let Some(SummaryPage::Messages(lines)) = trace.expand(SummaryId::Added(root), 0, 8) else {
        panic!()
    };
    assert_eq!(
        lines.iter().map(|i| i.seq).collect::<Vec<_>>(),
        [new.seq - 1, new.seq]
    );
    assert!(matches!(&lines[0].event, Entry::Answer { answer, .. }
        if matches!(&answer.blocks[..], [Block::Call {args,..}] if args.0.contains("kept"))));
}

#[tokio::test]
async fn a_partial_withdrawal_preserves_the_other_answer_parts() {
    let dir = Folder::new("trace-answer");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let response = s
        .record(reply(
            vec![Block::Text("remove".into()), Block::Text("keep".into())],
            Stop::Done,
        ))
        .await
        .unwrap();
    let root = s
        .record(shortened(response.seq, "handoff"))
        .await
        .unwrap()
        .seq;
    s.record(Entry::Withdrawn {
        source: s.line_source(&response, 0),
    })
    .await
    .unwrap();
    let trace = db.entries(&key()).unwrap().summary_trace();
    let Some(SummaryPage::Messages(lines)) = trace.expand(SummaryId::Added(root), 0, 1) else {
        panic!()
    };
    assert_eq!(lines[0].seq, response.seq);
    let Some(SummaryPage::Summaries(children)) = trace.expand(SummaryId::Recorded(root), 1, 1)
    else {
        panic!()
    };
    assert_eq!(children[0].text, "keep");
    assert!(matches!(&lines[0].event, Entry::Answer { answer, .. }
        if answer.blocks == [Block::Text(String::new()), Block::Text("keep".into())]));
}

#[tokio::test]
async fn late_execution_owns_only_the_completed_call_even_across_a_handoff() {
    let dir = Folder::new("trace-delayed");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let block = Block::Call {
        id: "later".into(),
        item_id: None,
        tool: "read".into(),
        args: Json(r#"{"name":"indigo"}"#.into()),
    };
    let batch = s
        .record_batch(vec![
            reply(vec![block.clone()], Stop::Calls),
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
    let Entry::Shortened(mut summary) = shortened(batch.last().unwrap().seq, "indigo") else {
        unreachable!()
    };
    summary.anchors.open_calls.push("later".into());
    let handoff = s.record(Entry::Shortened(summary)).await.unwrap();
    s.record(reply(vec![block], Stop::CutOff)).await.unwrap();
    let late = s
        .record(Entry::ToolResult {
            id: "later".into(),
            text: "done".into(),
            how: How::Done,
            view: 0..4,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        })
        .await
        .unwrap();
    let trace = db.entries(&key()).unwrap().summary_trace();
    let Some(SummaryPage::Messages(lines)) = trace.expand(SummaryId::Added(handoff.seq), 0, 1)
    else {
        panic!("lost original call")
    };
    assert_eq!(lines[0].seq, batch[0].seq);
    s.record(Entry::Withdrawn {
        source: s.line_source(&late, 0),
    })
    .await
    .unwrap();
    let trace = db.entries(&key()).unwrap().summary_trace();
    assert!(trace.latest().unwrap().text.is_empty());
    assert!(trace.expand(SummaryId::Added(handoff.seq), 0, 1).is_none());
}

#[tokio::test]
async fn rebuilding_in_a_fork_acknowledges_only_losses_seen_by_that_snapshot() {
    for missing in [false, true] {
        let dir = Folder::new("trace-rebuild");
        let db = Sessions::at(&dir.0);
        let mut root = start(&db).await;
        let path = dir.journal();
        let copy = db.fork(&key(), 11, "copy").await.unwrap();
        let mut s = resume(&db, &copy).await;
        let cut = say(&mut s, 2, "local").await;
        s.record(shortened(cut, "contains original")).await.unwrap();
        let first = root.line_source(&root.items().unwrap()[1], 0);
        let second = root.line_source(&root.items().unwrap()[4], 0);
        if missing {
            drop(root);
            fs::remove_file(path).unwrap();
        } else {
            root.record(Entry::Withdrawn { source: first })
                .await
                .unwrap();
            drop(root);
        }
        let view = db.rebuild_view(&copy).unwrap();
        assert!(
            view.entries
                .clone()
                .summary_trace()
                .latest()
                .unwrap()
                .text
                .is_empty()
        );
        let Entry::Shortened(clean) = shortened(cut, "local only") else {
            unreachable!()
        };
        let rebuilt = s.record_rebuilt(&view, clean.clone()).await.unwrap();
        assert!(s.record_rebuilt(&view, clean).await.is_err());
        drop(s);
        let checked = db.entries(&copy).unwrap();
        assert!(checked.withdrawn.contains(&(rebuilt.seq - 1)));
        assert_eq!(checked.summary_trace().latest().unwrap().text, "local only");
        let mut s = resume(&db, &copy).await;
        let further = say(&mut s, 3, "another").await;
        let next = s.record(shortened(further, "more")).await.unwrap();
        let nested = db.fork(&copy, next.seq, "nested").await.unwrap();
        for k in [&copy, &nested] {
            assert_eq!(
                db.entries(k)
                    .unwrap()
                    .summary_trace()
                    .latest()
                    .unwrap()
                    .text,
                "more"
            );
        }
        if !missing {
            let mut root = resume(&db, &key()).await;
            root.record(Entry::Withdrawn { source: second })
                .await
                .unwrap();
            for k in [&copy, &nested] {
                let checked = db.entries(k).unwrap();
                assert!(checked.withdrawn.contains(&rebuilt.seq));
                assert!(checked.summary_trace().latest().unwrap().text.is_empty());
            }
        }
    }
}

#[tokio::test]
async fn losing_the_rest_of_an_answer_invalidates_a_partial_rebuild() {
    let dir = Folder::new("trace-missing-part");
    let db = Sessions::at(&dir.0);
    let mut root = start(&db).await;
    let path = dir.journal();
    let prefix = fs::read(&path).unwrap();
    let answer = root
        .record(reply(
            vec![Block::Text("remove".into()), Block::Text("keep".into())],
            Stop::Done,
        ))
        .await
        .unwrap();
    let copy = db.fork(&key(), answer.seq, "copy").await.unwrap();
    root.record(Entry::Withdrawn {
        source: root.line_source(&answer, 0),
    })
    .await
    .unwrap();
    drop(root);
    let mut s = resume(&db, &copy).await;
    let view = db.rebuild_view(&copy).unwrap();
    let Entry::Shortened(clean) = shortened(answer.seq, "keep") else {
        unreachable!()
    };
    let rebuilt = s.record_rebuilt(&view, clean).await.unwrap();
    let latest = || {
        db.entries(&copy)
            .unwrap()
            .summary_trace()
            .latest()
            .unwrap()
            .text
            .clone()
    };
    assert_eq!(latest(), "keep");
    let partial = fs::read(&path).unwrap();
    fs::write(&path, &prefix).unwrap();
    assert!(db.entries(&copy).unwrap().withdrawn.contains(&rebuilt.seq));
    assert!(latest().is_empty());

    // Rebuild twice as the original disappears and comes back. Neither
    // rebuild may confer its own source visibility on the other one.
    for (original, summary) in [(&prefix, "no answer"), (&partial, "keep again")] {
        fs::write(&path, original).unwrap();
        let view = db.rebuild_view(&copy).unwrap();
        let Entry::Shortened(clean) = shortened(answer.seq, summary) else {
            unreachable!()
        };
        s.record_rebuilt(&view, clean).await.unwrap();
        assert_eq!(latest(), summary);
    }
    fs::write(&path, &prefix).unwrap();
    assert!(latest().is_empty());
}

#[tokio::test]
async fn extraction_groups_follow_placement_and_keep_the_call_with_its_result() {
    let dir = Folder::new("leaf-groups");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let delayed = MessageId(22);
    s.record(Entry::Words(Message {
        id: delayed,
        delivery: Delivery::Immediate,
        text: "queued".into(),
        files: vec![],
        speaker: None,
    }))
    .await
    .unwrap();
    let cut = say(&mut s, 2, "first").await;
    let next = say(&mut s, 3, "next").await;
    s.record(shortened(cut, "two")).await.unwrap();
    s.record(shortened(cut, "rebuilt")).await.unwrap();
    let end = s.record(Entry::Placed(delayed)).await.unwrap().seq;
    let owner = &key().owner;
    let (source, _) = db.ended(owner).await.unwrap().pop().unwrap();
    let grouped = db
        .grouped_stretches(owner, &[source])
        .await
        .unwrap()
        .pop()
        .unwrap();
    let groups = grouped.groups;
    assert_eq!(groups.len(), grouped.stretch.lines.len());
    assert_eq!(groups[3], groups[4]);
    assert_eq!(groups[4].after_cut, 0);
    assert_eq!(groups[5].exchange, end);
    assert_eq!(groups[5].after_cut, cut);
    assert_eq!(groups[6].exchange, cut);
    assert_eq!(groups[6].after_cut, 8);
    assert_eq!(groups[7].exchange, next);
    assert_eq!(groups[7].after_cut, cut);
}
