// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    BoxFuture, Store,
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Gate, Rules};
use psyche_record::Session;
use psyche_types::*;
struct Yes;
#[path = "support/batch.rs"]
mod batch;
#[path = "support/settlement.rs"]
mod settlement;
#[path = "support/truncated.rs"]
mod truncated;
impl Rules for Yes {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}
struct Memory;
impl Store for Memory {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async move {
            Ok(Opened {
                writer: Writer::issue(key, 1),
                lines: vec![],
                torn: false,
            })
        })
    }
    fn append<'a>(
        &'a self,
        _: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move { Ok(after + lines.len() as u64) })
    }
}
fn key(n: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "p", "a").unwrap(),
        name: n.into(),
    }
}
fn grant() -> ChildGrant {
    ChildGrant {
        tools: vec![],
        folder: "/work".into(),
        limits: Limits {
            turns: 9,
            retries: 1,
            deaths: 2,
            all_deaths: 3,
            ms: 1000,
        },
    }
}
async fn session() -> Session<Memory> {
    let mut s = Session::open(key("s"), RunId(1), &Gate::new(Box::new(Yes)), Memory)
        .await
        .unwrap();
    s.record(Entry::Opened(Box::new(Opening {
        affinity: key("s"),
        format: Format::Messages,
        model: "m".into(),
        effort: "e".into(),
        thinking: None,
        max_output: 9,
        lane: Lane("l".into()),
        fixed: "f".into(),
        tail: "".into(),
        tools: vec![],
        shape: None,
        grant: grant(),
        parent: None,
    })))
    .await
    .unwrap();
    s
}
fn words(id: u64) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Immediate,
        text: "wait, one more thing".into(),
    })
}
fn calls(ids: &[&str]) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: ids
                .iter()
                .map(|i| Block::Call {
                    item_id: None,
                    id: (*i).into(),
                    tool: "t".into(),
                    args: Json("{}".into()),
                })
                .collect(),
            end: Some(Stop::Calls),
            native_stop: None,
        },
    }
}
fn done() -> Entry {
    Entry::Answer {
        request: 2,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text("ok".into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    }
}
fn result(id: &str, text: &str) -> Entry {
    Entry::ToolResult {
        id: id.into(),
        text: text.into(),
        how: How::Done,
        view: 0..text.len(),
    }
}
fn started(id: &str) -> Entry {
    Entry::ChildStarted(ChildStarted {
        call_id: id.into(),
        child: key("child"),
        grant: grant(),
        carry: None,
    })
}
fn settled(id: &str) -> Entry {
    Entry::ChildSettled(ChildSettled {
        call_id: id.into(),
        how: ChildHow::Done,
        result: "found it".into(),
    })
}

fn ended() -> Entry {
    Entry::Ended {
        why: "keeps dying".into(),
        answer: None,
    }
}

#[tokio::test]
async fn child_start_requires_an_outstanding_call_and_allows_reuse() {
    let mut s = session().await;
    assert_eq!(
        s.record(started("a")).await,
        Err(StoreError::Damaged { seq: 2 })
    );
    s.record_batch(vec![calls(&["a"]), result("a", "done")])
        .await
        .unwrap();
    assert_eq!(
        s.record(started("a")).await,
        Err(StoreError::Damaged { seq: 4 })
    );
    s.record_batch(vec![calls(&["a"]), started("a"), settled("a")])
        .await
        .unwrap();
    let Entry::ChildStarted(mut next) = started("a") else {
        unreachable!()
    };
    next.child = key("second");
    assert_eq!(
        s.record(Entry::ChildStarted(next.clone())).await,
        Err(StoreError::Damaged { seq: 7 })
    );
    s.record_batch(vec![
        calls(&["a"]),
        Entry::ChildStarted(next),
        settled("a"),
        ended(),
    ])
    .await
    .unwrap();
}

#[tokio::test]
async fn child_start_cannot_take_another_runs_call() {
    let path = std::env::temp_dir().join(format!("foreign-child-{}.jsonl", std::process::id()));
    let mut s = session().await;
    s.record(calls(&["a"])).await.unwrap();
    let store = psyche_record::FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store.append(&mut writer, 0, s.read()).await.unwrap();
    drop(store);
    let mut other = reopen(&path, 2).await;
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        other.record(started("a")).await,
        Err(StoreError::Damaged { seq: 3 })
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(other);
    reopen(&path, 1)
        .await
        .record_batch(vec![started("a"), settled("a"), ended()])
        .await
        .unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn legacy_orphan_child_start_keeps_its_sequence_without_blocking_end() {
    for completed in [false, true] {
        let path = std::env::temp_dir().join(format!("orphan-{}.jsonl", std::process::id()));
        let mut s = session().await;
        let mut donor = session().await;
        if completed {
            s.record_batch(vec![calls(&["a"]), result("a", "done")])
                .await
                .unwrap();
            donor.record(words(1)).await.unwrap();
        } else {
            s.record(words(1)).await.unwrap();
        }
        // Copy a correctly encoded start at the same physical position, but
        // without the corresponding live call, as accepted by an old writer.
        donor
            .record_batch(vec![calls(&["a"]), started("a")])
            .await
            .unwrap();
        let mut lines = s.read().to_vec();
        lines.push(donor.read().last().unwrap().clone());
        let store = psyche_record::FileStore::open(&path).unwrap();
        let mut writer = store.open(key("s")).await.unwrap().writer;
        store.append(&mut writer, 0, &lines).await.unwrap();
        drop(store);
        let mut recovered = reopen(&path, 1).await;
        assert_eq!(recovered.read(), lines);
        assert_eq!(recovered.items().unwrap(), s.items().unwrap());
        assert_eq!(
            recovered.record(ended()).await.unwrap().seq,
            lines.len() as u64 + 1
        );
        drop(recovered);
        assert_eq!(
            reopen(&path, 2)
                .await
                .items()
                .unwrap()
                .last()
                .unwrap()
                .event,
            ended()
        );
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn child_blocks_end_until_the_last_settlement() {
    let mut s = session().await;
    let Entry::ChildStarted(mut second) = started("b") else {
        unreachable!()
    };
    second.child = key("other");
    s.record_batch(vec![
        calls(&["a", "b"]),
        started("a"),
        Entry::ChildStarted(second),
    ])
    .await
    .unwrap();
    let before = s.read().to_vec();
    assert_eq!(s.record(ended()).await, Err(StoreError::Damaged { seq: 5 }));
    assert_eq!(
        s.record_batch(vec![settled("a"), ended()]).await,
        Err(StoreError::Damaged { seq: 6 })
    );
    assert_eq!(s.read(), before);
    s.record_batch(vec![settled("a"), settled("b"), ended()])
        .await
        .unwrap();
}

async fn child_file(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("child-{tag}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("parent.jsonl");
    let mut s = session().await;
    s.record_batch(vec![
        calls(&["a"]),
        started("a"),
        Entry::Pending { id: "a".into() },
    ])
    .await
    .unwrap();
    let store = psyche_record::FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store.append(&mut writer, 0, s.read()).await.unwrap();
    (dir, path)
}

async fn reopen(path: &std::path::Path, run: u64) -> Session<psyche_record::FileStore> {
    Session::open(
        key("s"),
        RunId(run),
        &Gate::new(Box::new(Yes)),
        psyche_record::FileStore::open(path).unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn review_legacy_settlement_by_a_recovery_run_closes_the_original_child() {
    let (dir, path) = child_file("legacy-recovery").await;
    let old = Json(
        serde_json::json!({"item":{
            "v":1,"seq":5,"revision":1,"at":10,"run":2,"kind":"child_settled",
            "data":{"call_id":"a","how":"done","result":"found it"}
        }})
        .to_string(),
    );
    let store = psyche_record::FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store
        .append(&mut writer, 4, std::slice::from_ref(&old))
        .await
        .unwrap();
    drop(store);
    let mut s = reopen(&path, 1).await;
    assert_eq!(s.read()[4], old);
    assert_eq!(s.items().unwrap()[4].event, settled("a"));
    assert!(s.record(settled("a")).await.is_err());
    s.record(ended()).await.unwrap();
    drop(s);
    assert_eq!(reopen(&path, 2).await.items().unwrap().len(), 6);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn child_cannot_be_settled_by_another_run() {
    let (dir, path) = child_file("wrong-run").await;
    let mut other = reopen(&path, 2).await;
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        other.record(settled("a")).await,
        Err(StoreError::Damaged { seq: 5 })
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    other.record(ended()).await.unwrap();
    drop(other);
    let mut original = reopen(&path, 1).await;
    original
        .record_batch(vec![settled("a"), ended()])
        .await
        .unwrap();
    drop(original);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn child_survives_a_torn_or_premature_legacy_end() {
    for torn in [true, false] {
        let (dir, path) = child_file("legacy").await;
        let store = psyche_record::FileStore::open(&path).unwrap();
        let mut writer = store.open(key("s")).await.unwrap().writer;
        let old = Json(
            serde_json::json!({"item":{
                "v":1,"seq":5,"revision":1,"at":10,"run":1,"kind":"ended",
                "data":{"why":"keeps dying","answer":null}
            }})
            .to_string(),
        );
        store.append(&mut writer, 4, &[old]).await.unwrap();
        drop(store);
        if torn {
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        }
        let mut s = reopen(&path, 1).await;
        assert_eq!(s.torn(), torn);
        assert_eq!(s.items().unwrap().len(), 4);
        let next = if torn { 5 } else { 6 };
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            s.record(ended()).await,
            Err(StoreError::Damaged { seq: next })
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let unknown = Entry::ChildSettled(ChildSettled {
            call_id: "a".into(),
            how: ChildHow::Unknown,
            result: "unknown".into(),
        });
        let saved = s
            .record_batch(vec![unknown.clone(), ended()])
            .await
            .unwrap();
        assert_eq!(saved[0].seq, next);
        drop(s);
        let items = reopen(&path, 2).await.items().unwrap().to_vec();
        assert_eq!(items.len(), 6);
        assert_eq!(items[4].event, unknown);
        assert_eq!(items[4].run, RunId(1));
        assert_eq!(items[5].event, ended());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
#[tokio::test]
async fn words_that_come_while_a_tool_runs_are_kept_at_once() {
    let mut s = session().await;
    s.record(words(1)).await.unwrap();
    s.record(calls(&["c1"])).await.unwrap();
    assert!(
        s.record(words(2)).await.is_ok(),
        "a power cut now loses words the person was told are taken"
    );
}
#[tokio::test]
async fn words_can_be_read_while_a_person_is_asked() {
    let mut s = session().await;
    s.record(words(1)).await.unwrap();
    s.record(calls(&["c1"])).await.unwrap();
    s.record(Entry::Question {
        why: QuestionWhy::Permission,
        id: QuestionId(1),
        call_id: "c1".into(),
        call: Call {
            act: Act {
                id: 0,
                rev: 0,
                kind: Kind::Outward,
            },
            tool: "t".into(),
            args: "{}".into(),
        },
    })
    .await
    .unwrap();
    assert!(
        s.record(words(2)).await.is_ok(),
        "the question may stay open for days"
    );
}
#[tokio::test]
async fn redaction_markers_survive_repeated_checks_without_hiding_neighboring_values() {
    let mut s = session()
        .await
        .with_hidden(vec!["redacted".into(), "secret".into()]);
    let marker = psyche_masking::SECRET;
    let key = format!("ghp_{}", "A1".repeat(18));
    let text = format!("redacted {marker} secret {key} «redacted:secret…»");
    let expected = format!("{marker} {marker} {marker} «redacted:ghp_…» «{marker}:{marker}…»");
    assert_eq!(s.stored_text(&text), expected);
    assert_eq!(s.stored_text(&expected), expected);
    s.record(calls(&["c1"])).await.unwrap();
    let item = s.record(result("c1", &text)).await.unwrap();
    assert!(matches!(item.event, Entry::ToolResult { text, .. } if text == expected));
}

#[tokio::test]
async fn interrupted_child_masks_only_a_terminal_prefix() {
    for how in [ChildHow::Cut, ChildHow::Unknown, ChildHow::Done] {
        let mut s = session()
            .await
            .with_hidden(vec!["correct horse battery".into()]);
        s.record(calls(&["c1"])).await.unwrap();
        s.record(started("c1")).await.unwrap();
        let item = s
            .record(Entry::ChildSettled(ChildSettled {
                call_id: "c1".into(),
                how,
                result: "correct! correct\\nhorse ba".into(),
            }))
            .await
            .unwrap();
        let Entry::ChildSettled(child) = item.event else {
            panic!("missing child")
        };
        assert_eq!(child.how, how);
        let expected = if how == ChildHow::Done {
            "correct! correct\\nhorse ba"
        } else {
            "correct! «redacted-secret»"
        };
        assert_eq!(child.result, expected);
    }
}

#[tokio::test]
async fn late_output_masks_only_matching_escape_spans() {
    let mut s = session().await.with_hidden(vec![
        "a🦀/Ω".into(),
        "b\"\\\x08\x0c\n\r\tz".into(),
        "pa&ss-word-1".into(),
    ]);
    record_all(
        &mut s,
        vec![
            calls(&["c1"]),
            asked(1, "c1"),
            yes(1),
            Entry::Pending { id: "c1".into() },
        ],
    )
    .await;
    let raw = r#"HTTP 200
  {"dsn":"pa\u0026ss-word-1", "other":"\u0061\uD83e\uDD80\/\u03a9"} b\"\\\b\f\n\r\tz \u0041"#;
    let item = s.record(result("c1", raw)).await.unwrap();
    let Entry::LateTool { text, .. } = item.event else {
        panic!("missing late result")
    };
    assert_eq!(
        text,
        r#"HTTP 200
  {"dsn":"«redacted-secret»", "other":"«redacted-secret»"} «redacted-secret» \u0041"#
    );
}

#[tokio::test]
async fn uninspectable_results_keep_their_outcome() {
    let mut s = session()
        .await
        .with_hidden(vec!["line one\nline two".into()]);
    s.record(calls(&["c1", "c2"])).await.unwrap();
    s.record(started("c1")).await.unwrap();
    let output = r#"{"key":"line one\nline two"}"#;
    let tool = s.record(result("c2", output)).await.unwrap();
    assert!(
        matches!(tool.event, Entry::ToolResult { how: How::Done, text, .. }
        if text.contains(psyche_masking::SECRET) && !text.contains("line two"))
    );
    let child = s
        .record(Entry::ChildSettled(ChildSettled {
            call_id: "c1".into(),
            how: ChildHow::Failed,
            result: r#"{"partial":"#.into(),
        }))
        .await
        .unwrap();
    assert!(matches!(child.event, Entry::ChildSettled(c)
        if c.how == ChildHow::Failed && c.result == r#"{"partial":"#));
}

#[tokio::test]
async fn a_child_may_end_after_the_conversation_went_on() {
    let mut s = session().await;
    s.record(words(1)).await.unwrap();
    s.record(calls(&["c1"])).await.unwrap();
    s.record(started("c1")).await.unwrap();
    s.record(Entry::Pending { id: "c1".into() }).await.unwrap();
    s.record(words(2)).await.unwrap();
    s.record(done()).await.unwrap();
    assert!(
        s.record(settled("c1")).await.is_ok(),
        "the result of the child cannot be recorded"
    );
}
#[tokio::test]
async fn a_done_act_is_kept_although_a_child_before_it_still_runs() {
    let mut s = session().await;
    s.record(words(1)).await.unwrap();
    s.record(calls(&["c1", "c2"])).await.unwrap();
    s.record(started("c1")).await.unwrap();
    assert!(
        s.record(result("c2", "sent")).await.is_ok(),
        "a power cut now leaves an outward act without its result"
    );
}

#[tokio::test]
async fn a_long_session_does_not_get_slower() {
    let mut s = session().await;
    let text = "x".repeat(2000);
    s.record(words(1)).await.unwrap();
    for size in [150, 3000] {
        while s.read().len() < size {
            let id = format!("c{}", s.read().len());
            s.record(calls(&[&id])).await.unwrap();
            s.record(result(&id, &text)).await.unwrap();
        }
        assert_eq!(s.validation_visits(), size);
        let before = s.validation_visits();
        s.record(words(size as u64)).await.unwrap();
        assert_eq!(s.validation_visits() - before, 1);
        s.record(Entry::Placed(MessageId(size as u64)))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn placement_waits_for_ordered_results_and_happens_once() {
    let mut s = session().await;
    s.record(calls(&["a", "b"])).await.unwrap();
    s.record(words(1)).await.unwrap();
    let place = Entry::Placed(MessageId(1));
    assert!(s.record(place.clone()).await.is_err());
    assert!(s.record(result("b", "early")).await.is_err());
    s.record(result("a", "first")).await.unwrap();
    s.record(result("b", "second")).await.unwrap();
    s.record(place.clone()).await.unwrap();
    assert!(s.record(place).await.is_err());
    assert!(s.record(Entry::Placed(MessageId(2))).await.is_err());
}

#[tokio::test]
async fn a_question_gets_one_placeholder_and_one_masked_late_message() {
    let mut s = session().await.with_hidden(vec!["private-value".into()]);
    s.record(calls(&["a", "b"])).await.unwrap();
    s.record(Entry::Question {
        why: QuestionWhy::Permission,
        id: QuestionId(1),
        call_id: "a".into(),
        call: Call {
            act: Act {
                id: 0,
                rev: 0,
                kind: Kind::Outward,
            },
            tool: "t".into(),
            args: "{}".into(),
        },
    })
    .await
    .unwrap();
    assert!(s.record(result("absent", "bad")).await.is_err());
    let actual = s.record(result("b", "sent")).await.unwrap();
    assert_eq!(actual.seq, 5);
    assert_eq!(
        s.items().unwrap()[3].event,
        Entry::Pending { id: "a".into() }
    );
    s.record(Entry::QuestionClosed {
        id: QuestionId(1),
        yes: true,
    })
    .await
    .unwrap();
    let late = s.record(result("a", "private-value")).await.unwrap();
    let Entry::LateTool { id, text, view, .. } = late.event else {
        panic!("missing late result");
    };
    assert_eq!(id, "a");
    assert_eq!(text, psyche_masking::SECRET);
    assert!(text.get(view).is_some());
    assert!(s.record(result("a", "again")).await.is_err());
}

#[tokio::test]
async fn shortening_keeps_unknown_child_and_tool_outcomes_at_the_cut() {
    let mut s = session().await;
    s.record(calls(&["child", "tool"])).await.unwrap();
    s.record(started("child")).await.unwrap();
    s.record(Entry::ToolResult {
        id: "tool".into(),
        text: String::new(),
        how: How::Unknown,
        view: 0..0,
    })
    .await
    .unwrap();
    let end = Entry::ChildSettled(ChildSettled {
        call_id: "child".into(),
        how: ChildHow::Unknown,
        result: String::new(),
    });
    let cut = s.record(end.clone()).await.unwrap().seq;
    assert!(s.record(end).await.is_err());
    let mut summary = Shortened {
        views: vec![],
        cut,
        summary: "summary".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors::default(),
        reason: "full".into(),
    };
    for id in ["tool", "child"] {
        assert!(s.record(Entry::Shortened(summary.clone())).await.is_err());
        summary.anchors.unknown_outcomes.push(id.into());
    }
    summary.views.push((u64::MAX, 0..1));
    assert!(s.record(Entry::Shortened(summary.clone())).await.is_err());
    summary.views.clear();
    s.record(Entry::Shortened(summary)).await.unwrap();
}

fn asked(id: u64, call: &str) -> Entry {
    Entry::Question {
        why: QuestionWhy::Permission,
        id: QuestionId(id),
        call_id: call.into(),
        call: Call {
            act: Act {
                id: 0,
                rev: 0,
                kind: Kind::Outward,
            },
            tool: "t".into(),
            args: "{}".into(),
        },
    }
}
fn yes(id: u64) -> Entry {
    Entry::QuestionClosed {
        id: QuestionId(id),
        yes: true,
    }
}
async fn record_all(s: &mut Session<Memory>, entries: Vec<Entry>) {
    for entry in entries {
        let shown = format!("{entry:?}");
        s.record(entry)
            .await
            .unwrap_or_else(|e| panic!("{shown}: {e:?}"));
    }
}

#[tokio::test]
async fn words_after_the_yes_and_before_the_act_find_their_place() {
    let mut s = session().await;
    record_all(
        &mut s,
        vec![
            words(1),
            Entry::Placed(MessageId(1)),
            calls(&["c1"]),
            asked(1, "c1"),
            yes(1),
            words(2),
            Entry::Pending { id: "c1".into() },
            Entry::Placed(MessageId(2)),
            done(),
            result("c1", "sent"),
        ],
    )
    .await;
}

#[tokio::test]
async fn an_outward_result_does_not_wait_for_an_approved_call_before_it() {
    let mut s = session().await;
    record_all(
        &mut s,
        vec![
            words(1),
            Entry::Placed(MessageId(1)),
            calls(&["c1", "c2"]),
            asked(1, "c1"),
            yes(1),
            result("c2", "sent"),
        ],
    )
    .await;
}

#[tokio::test]
async fn a_finished_or_unasked_call_cannot_be_put_off() {
    let mut s = session().await;
    record_all(
        &mut s,
        vec![
            words(1),
            Entry::Placed(MessageId(1)),
            calls(&["c1", "c2"]),
            asked(1, "c1"),
            yes(1),
            result("c1", "sent"),
        ],
    )
    .await;
    for id in ["c1", "c2"] {
        assert!(
            s.record(Entry::Pending { id: id.into() }).await.is_err(),
            "{id}"
        );
    }
    record_all(&mut s, vec![result("c2", "read")]).await;
}

#[tokio::test]
async fn a_view_outside_the_output_is_cut_to_it() {
    for (view, kept) in [(9..12, 4..4), (0..12, 0..4)] {
        let mut s = session().await;
        record_all(
            &mut s,
            vec![words(1), Entry::Placed(MessageId(1)), calls(&["c1"])],
        )
        .await;
        let sent = Entry::ToolResult {
            id: "c1".into(),
            text: "sent".into(),
            how: How::Done,
            view,
        };
        let Entry::ToolResult { text, view, .. } = s.record(sent).await.unwrap().event else {
            panic!("another entry")
        };
        assert_eq!((text.as_str(), view), ("sent", kept));
        record_all(&mut s, vec![done()]).await;
    }
}

#[tokio::test]
async fn rejected_batch_leaves_arrival_and_placement_retryable() {
    let mut s = session().await;
    let placed = Entry::Placed(MessageId(7));
    assert!(
        s.record_batch(vec![words(7), placed.clone(), placed.clone()])
            .await
            .is_err()
    );
    assert_eq!(s.read().len(), 1);
    let before = s.validation_visits();
    let batch = s.record_batch(vec![words(7), placed]).await.unwrap();
    assert_eq!(s.validation_visits() - before, 2);
    assert_eq!(batch[1].seq, 3);
}

#[tokio::test]
async fn only_the_interrupted_suffix_is_a_partial_value() {
    let mut s = session().await.with_hidden(vec!["violet meadow".into()]);
    s.record(calls(&["a"])).await.unwrap();
    let item = s
        .record(Entry::ToolResult {
            id: "a".into(),
            text: "violet sky\nviolet".into(),
            how: How::Cut,
            view: 0..usize::MAX,
        })
        .await
        .unwrap();
    let Entry::ToolResult { text, .. } = item.event else {
        unreachable!()
    };
    assert_eq!(text, "violet sky\n«redacted-secret»\n[tool stopped]");
}

#[tokio::test]
async fn partial_output_is_masked_even_for_a_surviving_worker() {
    use psyche_record::tools::Stopped;
    let mut s = session().await.with_hidden(vec!["hidden phrase".into()]);
    s.record(calls(&["a", "b"])).await.unwrap();
    for (id, gone, want) in [("a", true, How::Cut), ("b", false, How::Unknown)] {
        let result = Stopped {
            gone,
            text: "before hidden phrase".into(),
        }
        .into_result();
        let item = s.record(result.into_entry(id.into())).await.unwrap();
        let Entry::ToolResult {
            text, how, view, ..
        } = item.event
        else {
            panic!()
        };
        assert_eq!(how, want);
        let status = if gone {
            "tool stopped"
        } else {
            "tool outcome unknown"
        };
        assert_eq!(
            &text[view],
            format!("before {}\n[{status}]", psyche_masking::SECRET)
        );
    }
}

#[tokio::test]
async fn an_oversized_result_is_stored_whole_and_shown_in_part() {
    use psyche_types::output::VIEW;
    const SECRET: &str = "violet meadow";
    // The secret straddles the edge of an unmasked view from either side.
    let edge = "a".repeat(VIEW - 5);
    let raw = format!("{edge}{SECRET}{}{SECRET}{edge}", "🍊".repeat(VIEW));
    let mut s = session().await.with_hidden(vec![SECRET.into()]);
    let call = |id: &str, tool: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: tool.into(),
        args: Json("{}".into()),
    };
    s.record(Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![call("a", "shell"), call("b", "read"), call("c", "read")],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    })
    .await
    .unwrap();
    for (id, how, tail) in [
        ("a", How::Done, true),
        ("b", How::Done, false),
        ("c", How::Cut, true),
    ] {
        let item = s
            .record(Entry::ToolResult {
                id: id.into(),
                text: raw.clone(),
                how,
                view: 0..usize::MAX,
            })
            .await
            .unwrap();
        let Entry::ToolResult { text, view, .. } = item.event else {
            unreachable!()
        };
        assert!(text.len() > VIEW * 4 && !text.contains(SECRET));
        assert!(view.len() <= VIEW && view.len() > VIEW - 4);
        assert_eq!((view.start == 0, view.end == text.len()), (!tail, tail));
        let shown = &text[view];
        assert!(!shown.contains("violet") && !shown.contains("meadow"));
    }
    // A view chosen by the caller stays as it is.
    s.record(calls(&["d"])).await.unwrap();
    let whole = Entry::ToolResult {
        id: "d".into(),
        text: "b".repeat(VIEW * 2),
        how: How::Done,
        view: 0..VIEW * 2,
    };
    assert_eq!(s.record(whole.clone()).await.unwrap().event, whole);
}
