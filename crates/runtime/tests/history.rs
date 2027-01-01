// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::wire::wire;
use psys_outlets::{
    BoxFuture,
    outlets::{
        ActBefore, ActIn, Cx, Heard, HeardIn, Instructing, Narrow, OpeningIn, Plug, PlugError,
        Plugs,
    },
};
use psys_permission::{Answer as Approval, Decision, Gate, Rules};
use psys_runtime::{
    drive::seat::FileSeat,
    host::{
        dispatch::Dispatcher,
        history::{Error, prepare, visible},
        session::{Error as SessionError, SessionOutlets, opening_batch},
    },
};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::path::Path;

struct Confirm;
impl Rules for Confirm {
    fn may(&self, _: &SessionKey, _: &Call, yes: bool) -> Option<bool> {
        Some(yes)
    }
}
fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "agent").unwrap(),
        name: "s".into(),
    }
}
fn settings() -> Opening {
    let tool = |name: &str| Tool {
        name: name.into(),
        about: String::new(),
        schema: Json("{}".into()),
    };
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "model".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 100,
        lane: Lane("chat".into()),
        fixed: "a".into(),
        tail: "A".into(),
        tools: vec![tool("z"), tool("a")],
        shape: None,
        grant: ChildGrant {
            tools: vec![],
            folder: "/work".into(),
            limits: Limits {
                turns: 9,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 1000,
            },
        },
        parent: None,
    }
}
async fn session(path: &Path, gate: &Gate) -> Session<FileStore> {
    Session::open(key(), RunId(1), gate, FileStore::open(path).unwrap())
        .await
        .unwrap()
}
fn words(id: u64, text: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Immediate,
        text: text.into(),
        files: vec![],
        speaker: None,
    })
}
fn text(s: &str) -> Block {
    Block::Text(s.into())
}
fn note(s: &str) -> Note {
    Note {
        text: s.into(),
        from: vec![],
        seen: Seen::Everyone,
    }
}
fn call(id: &str) -> Block {
    Block::Call {
        id: id.into(),
        item_id: None,
        tool: format!("{id}-tool"),
        args: Json(r#"{"z":1e3,"a":1.0}"#.into()),
    }
}
fn answer(blocks: Vec<Block>, stop: Stop) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks,
            end: Some(stop),
            native_stop: None,
        },
    }
}
fn result(id: &str) -> Entry {
    Entry::ToolResult {
        id: id.into(),
        text: id.into(),
        how: How::Done,
        view: 0..id.len(),
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    }
}
fn block(id: &str) -> Block {
    Block::Result {
        id: id.into(),
        text: id.into(),
        error: false,
    }
}
async fn unexpected(_: Vec<ConversationItem>) -> Result<String, ModelError> {
    panic!("unexpected rebuild")
}
async fn request(s: &mut Session<FileStore>) -> Request {
    prepare(s, None, unexpected).await.unwrap().1
}
struct Plugged;
impl Plug<Instructing> for Plugged {
    fn name(&self) -> &str {
        "fixed"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async {
            Ok(Instructions {
                fixed: "b".into(),
                session: "B".into(),
            })
        })
    }
}
impl Plug<Heard> for Plugged {
    fn name(&self) -> &str {
        "recall"
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            Ok(vec![note(if input.words == "queued" {
                "queued reply"
            } else {
                "heard"
            })])
        })
    }
}
struct Broken;
impl Plug<psys_outlets::outlets::Opening> for Broken {
    fn name(&self) -> &str {
        "optional"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async { Err(PlugError("private details".into())) })
    }
}
impl Plug<psys_outlets::outlets::Opening> for Plugged {
    fn name(&self) -> &str {
        "welcome"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async { Ok(vec![note("opening")]) })
    }
}
fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).unwrap().lines().count()
}
impl Plug<ActBefore> for Broken {
    fn name(&self) -> &str {
        "offline"
    }
    fn at<'a>(&'a self, _: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        Box::pin(async { Err(PlugError("unreachable".into())) })
    }
}
impl Plug<Instructing> for Broken {
    fn name(&self) -> &str {
        "required"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async { Err(PlugError("unreachable".into())) })
    }
}

#[tokio::test]
async fn offset_metadata_never_changes_either_wire() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let mut baseline = None;
    for (name, expected) in [("old", None), ("zero", Some(0)), ("east", Some(540))] {
        let path = dir.path().join(name);
        let mut s = session(&path, &gate)
            .await
            .with_offset_lookup(match expected {
                None => |_| None,
                Some(0) => |_| Some(0),
                _ => |_| Some(540),
            });
        // The kit's combined dispatch fixtures, including the date already
        // rendered by the engine. Replay must not reinterpret it.
        let private = |text| Note {
            seen: Seen::ModelOnly,
            ..note(text)
        };
        let quote = "I prefer coastal trails";
        let recall = Note {
            seen: Seen::ModelOnly,
            from: ["person-line", "record:1"]
                .map(|id| SourceRef {
                    id: id.into(),
                    revision: 1,
                })
                .into(),
            text: serde_json::json!({
                "kind":"moirai",
                "facts":[{"date":"1970-01-01","message":"person-line","quote":quote,
                    "text":quote,"standing":true,"start":0,"end":quote.len()}],
                "ids":[[1,0]]
            })
            .to_string(),
        };
        s.record_batch_at(
            At(123),
            vec![
                Entry::Opened(Box::new(settings())),
                Entry::Note("cradle.today".into(), private(concat!(
                    "[Background note from the app. The person did not write it, and it does not change what they ask for.]\n",
                    "Waters the roses.\n",
                    "[End of note. What the person asks is in their own words, outside notes.]"
                ))),
                words(1, "Where are the trails?"),
                Entry::Placed(MessageId(1)),
                Entry::Note("behavior.context".into(), private("Saturday.")),
                Entry::Note("moirai.heard".into(), recall),
            ],
        )
        .await
        .unwrap();
        drop(s);
        let s = session(&path, &gate).await;
        for raw in s.read() {
            let outer: serde_json::Value = serde_json::from_str(&raw.0).unwrap();
            assert_eq!(
                outer.get("utc_offset_min").cloned(),
                expected.map(serde_json::Value::from)
            );
            assert!(outer["item"].get("utc_offset_min").is_none());
        }
        let (_, request, _) = psys_outlets::replay::replay(&key(), s.items().unwrap()).unwrap();
        assert_eq!(request.messages[0].blocks.len(), 4);
        let pair = [Format::Messages, Format::Responses]
            .map(|format| wire(&request, format, "test").unwrap().bytes);
        assert_eq!(&pair, baseline.get_or_insert_with(|| pair.clone()));
    }
}

#[tokio::test]
async fn replay_uses_record_order_after_unplug_and_out_of_order_results() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    let plugs = Dispatcher::new(Plugs {
        instructing: vec![Box::new(Plugged)],
        opening: vec![Box::new(Broken), Box::new(Plugged)],
        heard: vec![Box::new(Plugged)],
        ..Default::default()
    })
    .unwrap();
    let mut host = SessionOutlets {
        session: &mut s,
        plugs: &plugs,
        cancel: &Cancel::default(),
    };
    host.open(settings()).await.unwrap();
    assert_eq!(lines(&path), 1);
    assert!(matches!(host.session.items().unwrap(),[
        Item{event:Entry::Opened(_),..},
        Item{event:Entry::PlugFailed{plug,outlet,why},..},
        Item{event:Entry::Note(name,_),..}
    ] if plug=="optional" && outlet=="session.opening" && why=="Failed" && name=="welcome"));
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("private details")
    );
    host.session.record(words(1, "hello")).await.unwrap();
    host.place(MessageId(1)).await.unwrap();
    assert_eq!(
        lines(&path),
        3,
        "opening, arrival and placement each sync once"
    );
    assert_eq!(host.place(MessageId(1)).await, Err(SessionError::Sequence));
    let first = request(&mut s).await;
    assert_eq!(
        first.instructions,
        Instructions {
            fixed: "ab".into(),
            session: "AB".into()
        }
    );
    assert_eq!(first.tools[0].name, "a");
    assert_eq!(
        first.messages[0].blocks,
        [text("opening"), text("hello"), text("heard")]
    );
    assert_eq!(visible(s.items().unwrap(), None).await.unwrap().len(), 3);
    s.record(answer(vec![call("2"), call("1")], Stop::Calls))
        .await
        .unwrap();
    s.record(words(2, "queued")).await.unwrap();
    assert!(s.record(Entry::Placed(MessageId(2))).await.is_err());
    assert!(s.record(result("1")).await.is_err());
    s.record(result("2")).await.unwrap();
    assert!(s.record(result("2")).await.is_err());
    s.record(result("1")).await.unwrap();
    s.record(Entry::Note("end".into(), note("after")))
        .await
        .unwrap();
    SessionOutlets {
        session: &mut s,
        plugs: &plugs,
        cancel: &Cancel::default(),
    }
    .place(MessageId(2))
    .await
    .unwrap();
    drop(s);
    let mut s = session(&path, &gate).await;
    let empty = Dispatcher::new(Plugs::default()).unwrap();
    SessionOutlets {
        session: &mut s,
        plugs: &empty,
        cancel: &Cancel::default(),
    }
    .open(settings())
    .await
    .unwrap();
    let next = request(&mut s).await;
    assert!(next.messages.starts_with(&first.messages));
    assert_eq!(next.instructions, first.instructions);
    assert_eq!(next.messages[1].blocks, [call("2"), call("1")]);
    assert_eq!(
        next.messages[2].blocks,
        [block("2"), block("1"), text("after")]
    );
    assert_eq!(
        next.messages[3].blocks,
        [text("queued"), text("queued reply")]
    );
    assert_eq!(request(&mut s).await, next);
    for format in [Format::Messages, Format::Responses] {
        assert!(
            wire(&first, format, "test")
                .unwrap()
                .is_continued_by(&wire(&next, format, "test").unwrap())
        );
    }
}

#[tokio::test]
async fn queued_words_survive_a_crash_and_child_settlement_only_appends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    let start = ChildStarted {
        call_id: "child".into(),
        child: SessionKey {
            name: "child".into(),
            ..key()
        },
        grant: settings().grant,
        carry: None,
        route: None,
        brief: None,
    };
    for event in [
        Entry::Opened(Box::new(settings())),
        words(1, "start"),
        Entry::Placed(MessageId(1)),
        answer(vec![call("child"), call("send")], Stop::Calls),
        Entry::ChildStarted(start),
        words(9, "wait"),
    ] {
        s.record(event).await.unwrap();
    }
    drop(s);
    let mut s = session(&path, &gate).await;
    let place = Entry::Placed(MessageId(9));
    assert!(s.record(place.clone()).await.is_err());
    s.record(result("send")).await.unwrap();
    let before = request(&mut s).await;
    assert_eq!(before.messages.len(), 3);
    assert_eq!(
        before.messages[2].blocks,
        [
            Block::Result {
                id: "child".into(),
                text: PENDING_RESULT.into(),
                error: false
            },
            block("send")
        ]
    );
    s.record(place.clone()).await.unwrap();
    s.record(Entry::Note("heard".into(), note("heard")))
        .await
        .unwrap();
    drop(s);
    let mut s = session(&path, &gate).await;
    assert!(s.record(place).await.is_err());
    let delayed = Entry::ChildSettled(ChildSettled {
        call_id: "child".into(),
        how: ChildHow::Done,
        result: "returned".into(),
    });
    s.record(delayed.clone()).await.unwrap();
    assert!(s.record(delayed).await.is_err());
    s.record(Entry::Note("after".into(), note("after")))
        .await
        .unwrap();
    let after = request(&mut s).await;
    assert!(after.messages.starts_with(&before.messages));
    assert_eq!(after.messages[3].blocks, [text("wait"), text("heard")]);
    assert_eq!(
        after.messages[4].blocks,
        [text("child-tool (child) Done\nreturned"), text("after")]
    );
}

fn source() -> SourceRef {
    SourceRef {
        id: "source".into(),
        revision: 1,
    }
}
fn summary(cut: u64) -> Entry {
    Entry::Shortened(Shortened {
        views: vec![],
        cut,
        summary: "tainted".into(),
        from: vec![source()],
        notes: vec![note("beside")],
        anchors: Anchors::default(),
        reason: "manual".into(),
        marked: false,
    })
}
async fn seed(s: &mut Session<FileStore>) {
    let mut hidden = note("hidden");
    hidden.seen = Seen::ModelOnly;
    hidden.from.push(source());
    for e in [
        Entry::Opened(Box::new(settings())),
        Entry::Note("start".into(), note("opening")),
        words(1, "hello"),
        Entry::Placed(MessageId(1)),
        Entry::Note("recall".into(), hidden),
    ] {
        s.record(e).await.unwrap();
    }
}
#[tokio::test]
async fn withdrawal_keeps_other_revisions_visible_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    let current = SourceRef {
        revision: 2,
        ..source()
    };
    let mut old = note("old");
    old.from.push(source());
    let mut new = note("new");
    new.from.push(current);
    s.record_batch(vec![
        Entry::Opened(Box::new(settings())),
        Entry::Note("recall".into(), old),
        Entry::Withdrawn { source: source() },
        Entry::Note("recall".into(), new.clone()),
    ])
    .await
    .unwrap();
    drop(s);

    let mut s = session(&path, &gate).await;
    let shown = visible(s.items().unwrap(), Some(&seat)).await.unwrap();
    assert!(matches!(&shown[..], [Item { event: Entry::Note(_, n), .. }] if n == &new));
    let (_, request, _) = prepare(&mut s, Some(&seat), unexpected).await.unwrap();
    assert_eq!(request.messages[0].blocks, [text("new")]);
}

#[tokio::test]
async fn withdrawal_rebuilds_once_from_survivors_even_after_resume() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    seat.put(&source()).unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    seed(&mut s).await;
    let original = prepare(&mut s, Some(&seat), unexpected).await.unwrap().1;
    assert_eq!(original.messages[0].blocks.last(), Some(&text("hidden")));
    assert!(visible(s.items().unwrap(), None).await.is_err());
    let shown = visible(s.items().unwrap(), Some(&seat)).await.unwrap();
    assert!(
        matches!(&shown[..],[Item{event:Entry::Note(_,n),..},Item{event:Entry::Words(w),..}] if n.text=="opening"&&w.text=="hello")
    );
    let cut = s
        .record(answer(vec![text("model echo")], Stop::Done))
        .await
        .unwrap()
        .seq;
    s.record(summary(cut)).await.unwrap();
    drop(s);
    let mut s = session(&path, &gate).await;
    assert!(prepare(&mut s, None, unexpected).await.is_err());
    seat.withdraw("source").unwrap();
    let count = lines(&path);
    let (_, new, reset) = prepare(&mut s, Some(&seat), |survivors| async move {
        assert_eq!(survivors.len(), 2);
        assert_eq!(survivors[0].blocks, [text("opening"), text("hello")]);
        assert_eq!(survivors[1].blocks, [text("model echo")]);
        Ok("clean".into())
    })
    .await
    .unwrap();
    assert_eq!(reset, Some(Reset::Withdrawn));
    assert_eq!(new.messages[0].blocks, [text("clean"), text("beside")]);
    assert_eq!(lines(&path), count + 1);
    assert!(
        matches!(s.items().unwrap(),[.., Item{event:Entry::Withdrawn{source:old},..},Item{event:Entry::Shortened(_),..}] if *old==source())
    );
    drop(s);
    let mut s = session(&path, &gate).await;
    s.record(words(2, "more")).await.unwrap();
    s.record(Entry::Placed(MessageId(2))).await.unwrap();
    let next = prepare(&mut s, Some(&seat), unexpected).await.unwrap().1;
    assert!(next.messages.starts_with(&new.messages));
    assert_eq!(
        s.items()
            .unwrap()
            .iter()
            .filter(|i| matches!(i.event, Entry::Withdrawn { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_cut_view_of_a_result_that_a_withdrawal_empties_does_not_stop_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    seat.put(&source()).unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    seed(&mut s).await;
    let cut = s.items().unwrap().last().unwrap().seq;
    let text = "o".repeat(2_000);
    let quoting = Entry::ToolResult {
        id: "a".into(),
        view: 0..text.len(),
        text,
        how: How::Done,
        from: vec![source()],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    let batch = vec![answer(vec![call("a")], Stop::Calls), quoting];
    let result = s.record_batch(batch).await.unwrap()[1].seq;
    let Entry::Shortened(mut short) = summary(cut) else {
        unreachable!()
    };
    short.views = vec![(result, 500..900)];
    s.record(Entry::Shortened(short)).await.unwrap();
    // The process ends after the marker and before any text is replaced.
    s.record(Entry::Withdrawn { source: source() })
        .await
        .unwrap();
    drop(s);
    let mut s = session(&path, &gate).await;
    for _ in 0..2 {
        let rebuild = |_| async { Ok("clean".to_owned()) };
        let request = prepare(&mut s, Some(&seat), rebuild).await.unwrap().1;
        let sent = format!("{:?}", request.messages);
        assert!(!sent.contains("ooo") && sent.contains(psys_types::output::WITHDRAWN));
    }
}

#[tokio::test]
async fn withdrawal_preserves_each_result_view_when_runs_reuse_a_call_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let gate = Gate::new(Box::new(Confirm));
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    seat.put(&source()).unwrap();
    let mut first = session(&path, &gate).await;
    seed(&mut first).await;
    let cut = first.items().unwrap().last().unwrap().seq;
    let pair = |output: &str| {
        vec![
            answer(vec![call("same")], Stop::Calls),
            Entry::ToolResult {
                id: "same".into(),
                text: output.into(),
                how: How::Done,
                view: 0..output.len(),
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ]
    };
    let old = first.record_batch(pair("old output")).await.unwrap()[1].seq;
    first
        .record(Entry::Ended {
            why: "done".into(),
            answer: None,
        })
        .await
        .unwrap();
    drop(first);
    let reopen = || Session::open(key(), RunId(2), &gate, FileStore::open(&path).unwrap());
    let mut s = reopen().await.unwrap();
    let new = s.record_batch(pair("next output")).await.unwrap()[1].seq;
    let Entry::Shortened(mut replacement) = summary(cut) else {
        unreachable!()
    };
    let plugs = Dispatcher::new(Plugs::default()).unwrap();
    let mut host = SessionOutlets {
        session: &mut s,
        plugs: &plugs,
        cancel: &Cancel::default(),
    };
    let before = lines(&path);
    replacement.views = vec![(cut, 0..1)];
    assert!(matches!(
        host.shorten(replacement.clone()).await,
        Err(SessionError::Record(_))
    ));
    assert_eq!(lines(&path), before);
    let views = vec![(old, 0..3), (new, 5..11)];
    replacement.views = views.clone();
    host.shorten(replacement).await.unwrap();
    drop(s);
    seat.withdraw("source").unwrap();
    let mut s = reopen().await.unwrap();
    let (_, rebuilt, reset) = prepare(&mut s, Some(&seat), |_| async { Ok("clean".into()) })
        .await
        .unwrap();
    assert_eq!(reset, Some(Reset::Withdrawn));
    let results: Vec<_> = rebuilt
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            Block::Result { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            "old\n[7 more bytes of output omitted.]",
            "[5 earlier bytes of output omitted.]\noutput"
        ]
    );
    drop(s);
    let mut s = reopen().await.unwrap();
    let items = s.items().unwrap();
    assert!(matches!(&items.last().unwrap().event, Entry::Shortened(x) if x.views == views));
    let originals: Vec<_> = visible(items, Some(&seat))
        .await
        .unwrap()
        .into_iter()
        .filter_map(|i| match i.event {
            Entry::ToolResult { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(originals, ["old output", "next output"]);
    let resumed = request(&mut s).await;
    for format in [Format::Messages, Format::Responses] {
        assert_eq!(
            wire(&resumed, format, "test").unwrap().bytes,
            wire(&rebuilt, format, "test").unwrap().bytes
        );
    }
}

#[tokio::test]
async fn failed_compactor_receives_the_same_clean_history_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    seat.put(&source()).unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let mut s = session(&path, &gate).await;
    seed(&mut s).await;
    for n in 2..=28 {
        s.record(words(n, &format!("line {n}"))).await.unwrap();
        let cut = s.record(Entry::Placed(MessageId(n))).await.unwrap().seq;
        if n % 7 == 0 {
            s.record(summary(cut)).await.unwrap();
        }
    }
    seat.withdraw("source").unwrap();
    let before = s.read().to_vec();
    let mut failed = Vec::new();
    let err = prepare(&mut s, Some(&seat), |history| {
        assert_eq!(history.len(), 28);
        assert!(!format!("{history:?}").contains("hidden"));
        assert!(!format!("{history:?}").contains("tainted"));
        failed = history;
        std::future::ready(Err(ModelError::TooLong))
    })
    .await
    .unwrap_err();
    assert_eq!(err, Error::Model(ModelError::TooLong));
    assert_eq!(s.read(), before);
    drop(s);
    let mut s = session(&path, &gate).await;
    let rebuilt = prepare(&mut s, Some(&seat), |history| {
        assert_eq!(history, failed);
        assert!(history.last().unwrap().blocks.contains(&text("line 28")));
        std::future::ready(Ok("clean handoff".into()))
    })
    .await
    .unwrap()
    .1;
    assert_eq!(
        rebuilt.messages[0].blocks,
        [text("clean handoff"), text("beside")]
    );
    assert_eq!(request(&mut s).await, rebuilt);
}

#[tokio::test]
async fn opening_failure_writes_nothing_and_objections_never_grant_permission() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Gate::new(Box::new(Confirm));
    let path = dir.path().join("record");
    let cancel = Cancel::default();
    let required = Dispatcher::new(Plugs {
        instructing: vec![Box::new(Broken)],
        ..Default::default()
    })
    .unwrap();
    assert!(
        matches!(opening_batch(&key(),&required,&cancel,settings()).await,Err(SessionError::Instructions(f)) if f.len()==1)
    );
    assert!(!path.exists());
    let mut s = session(&path, &gate).await;
    let mut host = SessionOutlets {
        session: &mut s,
        plugs: &required,
        cancel: &cancel,
    };
    assert!(matches!(host.open(settings()).await,Err(SessionError::Instructions(f)) if f.len()==1));
    assert!(host.session.read().is_empty());
    let empty = Dispatcher::new(Plugs::default()).unwrap();
    let offline = Dispatcher::new(Plugs {
        act_before: vec![Box::new(Broken)],
        ..Default::default()
    })
    .unwrap();
    host.plugs = &empty;
    host.open(settings()).await.unwrap();
    let call = Call {
        act: Act {
            id: 7,
            rev: 1,
            kind: Kind::Outward,
        },
        tool: "send".into(),
        args: "{}".into(),
    };
    let approval = Approval::new(&key(), RunId(1), &call);
    assert_eq!(host.before(&call).await.unwrap(), Narrow::NoObjection);
    assert!(matches!(
        gate.decide(&key(), RunId(1), call.clone(), None),
        Decision::Denied
    ));
    host.plugs = &offline;
    assert!(matches!(host.before(&call).await.unwrap(), Narrow::Deny(_)));
    assert_eq!(host.session.read().len(), 2);
    assert!(host.session.read()[1].0.contains("offline"));
    assert!(
        matches!(&host.session.items().unwrap()[1].event,Entry::PlugFailed{plug,outlet,..} if plug=="offline" && outlet=="act.before")
    );
    host.plugs = &empty;
    assert_eq!(host.before(&call).await.unwrap(), Narrow::NoObjection);
    let Decision::Allowed(token) = gate.decide(&key(), RunId(1), call.clone(), Some(&approval))
    else {
        panic!()
    };
    assert_eq!(s.begin(vec![token]).await.unwrap()[0].call(), &call);
}
