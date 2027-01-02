// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Plug, PlugError, Plugs, Shortening, ShorteningIn};
use psys_runtime::Live;
use std::{collections::VecDeque, sync::Mutex};

#[path = "summary_retry.rs"]
mod summary_retry;

enum Step {
    Batch(&'static str),
    Text(&'static str),
    Long,
    Malformed,
    Later(Option<u64>),
    Hold,
    Stall(Arc<std::sync::atomic::AtomicBool>),
    Die,
}

struct Scenario {
    format: Format,
    steps: Mutex<VecDeque<Step>>,
    sent: Mutex<Vec<Wire>>,
    entered: Notify,
    release: Notify,
}

fn call(id: &str) -> Piece {
    Piece::Block(Block::Call {
        item_id: None,
        id: id.to_owned(),
        tool: "read".into(),
        args: Json(ARGS.into()),
    })
}

impl Model for Scenario {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(wire.clone());
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("extra request");
            let usage = Piece::Usage(Usage {
                input: Some(1800),
                cache_read: Some(500),
                cache_write: Some(10),
                output: Some(19),
                ..Default::default()
            });
            let text = match step {
                Step::Long => return Err(ModelError::TooLong),
                Step::Malformed => return Err(ModelError::MalformedStream("Invalid stream.")),
                Step::Later(after_ms) => return Err(ModelError::Later { after_ms }),
                Step::Batch(id) => {
                    let batch = [
                        usage,
                        Piece::Block(Block::Text(batch_text())),
                        call(id),
                        call(&format!("{id}-sibling")),
                        Piece::End(Stop::Calls),
                    ];
                    return Ok(Box::new(Pieces(batch.into_iter())) as Box<dyn Answering>);
                }
                Step::Text(s) => s,
                Step::Stall(expired) => {
                    // Observe the same instant a metered gateway settles its permit.
                    struct OnDrop<'a>(&'a Cancel, Arc<std::sync::atomic::AtomicBool>);
                    impl Drop for OnDrop<'_> {
                        fn drop(&mut self) {
                            self.1.store(self.0.expired(), SeqCst);
                        }
                    }
                    let _guard = OnDrop(cancel, expired);
                    std::future::pending().await
                }
                Step::Hold => {
                    self.entered.notify_one();
                    self.release.notified().await;
                    "held summary"
                }
                Step::Die => std::process::exit(86),
            };
            Ok(Box::new(Pieces(
                [usage, Piece::Text(text.into()), Piece::End(Stop::Done)].into_iter(),
            )) as Box<dyn Answering>)
        })
    }
}

/// What the model says beside the calls of a [`Step::Batch`].
fn batch_text() -> String {
    "work ".repeat(530)
}

const WINDOW: Option<u64> = Some(18_384);
const GOAL: &str = "fresh goal ";
const FORMATS: [Format; 2] = [Format::Responses, Format::Messages];

async fn start(
    path: &Path,
    format: Format,
    window: Option<u64>,
    steps: Vec<Step>,
) -> (Live, Arc<Scenario>, Arc<Counts>) {
    start_with_store(path, format, window, steps, std::convert::identity).await
}

async fn start_with_store<S: Store + 'static>(
    path: &Path,
    format: Format,
    window: Option<u64>,
    steps: Vec<Step>,
    wrap: fn(Counted) -> S,
) -> (Live, Arc<Scenario>, Arc<Counts>) {
    let how = if path.exists() {
        How::Resume
    } else {
        How::Create
    };
    let (mut parts, script, counts) = fixture_with_store(
        path,
        Scenario {
            format,
            steps: Mutex::new(steps.into()),
            sent: Mutex::default(),
            entered: Notify::new(),
            release: Notify::new(),
        },
        path.ends_with("ask"),
        wrap,
    );
    parts.context_window = window;
    let mut settings = opening("read");
    settings.format = format;
    let first = (how == How::Create).then(|| (GOAL.repeat(340), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, how, first)
        .await
        .unwrap();
    (live, script, counts)
}

async fn finish(live: Live, cuts: usize) -> Vec<Receipt> {
    timeout(Duration::from_secs(5), async {
        let mut events = live.events_after(0);
        let mut receipts = vec![];
        let mut reasons = vec![];
        let mut awaiting_reset = false;
        loop {
            match events.recv().await.expect("premature close").kind {
                EventKind::Ended { why, answer } => {
                    assert_eq!(why, "Answer");
                    assert_eq!(answer.as_deref(), Some("finished"));
                    break;
                }
                EventKind::Text(t) => assert!(t == "finished" || t == batch_text(), "{t}"),
                EventKind::Shortened { reason } => {
                    assert!(!awaiting_reset);
                    assert!(matches!(
                        reason.as_str(),
                        "context limit" | "request too long"
                    ));
                    reasons.push(reason);
                    awaiting_reset = true;
                }
                EventKind::Used(r) => {
                    assert_eq!(r.reset, awaiting_reset.then_some(Reset::Shortened));
                    if awaiting_reset {
                        assert_eq!(r.miss_reason.as_deref(), Some("compaction"));
                    }
                    awaiting_reset = false;
                    receipts.push(*r);
                }
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert_eq!(reasons.len(), cuts);
        assert!(!awaiting_reset);
        assert_eq!(
            receipts
                .iter()
                .filter(|r| r.reset == Some(Reset::Shortened))
                .count(),
            cuts
        );
        receipts
    })
    .await
    .unwrap()
}

fn body(w: &Wire) -> &str {
    std::str::from_utf8(&w.plain).unwrap()
}

use Step::*;

#[tokio::test]
async fn proactive_inside_one_run_keeps_each_batch_and_can_cut_again() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (live, script, counts) = start(
            &path,
            format,
            WINDOW,
            vec![
                Batch("one"),
                Text("handoff A"),
                Batch("two"),
                Text("handoff B"),
                Text("finished"),
            ],
        )
        .await;
        let receipts = finish(live, 2).await;
        assert_eq!(counts.launches.load(SeqCst), 4);
        assert_eq!(receipts.len(), 5);
        assert_eq!(receipts.iter().filter_map(|r| r.output).sum::<u64>(), 95);
        let sent = script.sent.lock().unwrap();
        for i in [1, 3] {
            assert!(sent[i - 1].is_continued_by(&sent[i]));
            assert!(body(&sent[i]).contains("Write only a concise handoff"));
            assert!(!sent[i].is_continued_by(&sent[i + 1]));
            assert_eq!(receipts[i + 1].reset, Some(Reset::Shortened));
        }
        assert!(body(&sent[2]).contains("handoff A"));
        assert!(!body(&sent[2]).contains(GOAL));
        assert!(body(&sent[4]).contains("handoff B"));
        assert!(body(&sent[4]).contains("two-sibling"));
        assert_eq!(body(&sent[4]).matches("sample data").count(), 2);
        assert!(!body(&sent[4]).contains("one-sibling"));
        assert!(fs::read_to_string(path).unwrap().contains(GOAL));
    }
}

#[tokio::test]
async fn refusal_summarizes_only_accepted_front_and_keeps_call_batch() {
    for format in FORMATS {
        for refused in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let summary = if refused { Long } else { Text("saved goal") };
            let (live, script, _) = start(
                &dir.path().join("chat"),
                format,
                None,
                vec![Batch("one"), Long, summary, Text("finished")],
            )
            .await;
            let receipts = finish(live, 1).await;
            assert_eq!(receipts.len(), 4);
            assert!(receipts[1].rejected);
            assert_eq!(receipts[2].rejected, refused);
            assert_ne!(receipts[2].miss_reason.as_deref(), Some("prefix_changed"));
            let sent = script.sent.lock().unwrap();
            assert!(sent[0].is_continued_by(&sent[2]));
            assert!(!body(&sent[2]).contains("one-sibling"));
            assert!(body(&sent[3]).contains(if refused { GOAL } else { "saved goal" }));
            assert_eq!(body(&sent[3]).matches("sample data").count(), 2);
        }
    }
}

#[tokio::test]
async fn proactive_summary_length_refusal_extracts_the_goal_instead_of_the_retained_batch() {
    let dir = tempfile::tempdir().unwrap();
    let (live, script, _) = start(
        &dir.path().join("chat"),
        Format::Responses,
        WINDOW,
        vec![Batch("one"), Long, Long, Long, Text("finished")],
    )
    .await;
    finish(live, 1).await;
    let sent = script.sent.lock().unwrap();
    assert_eq!(sent.len(), 5);
    assert!(body(&sent[1]).contains("concise handoff"));
    // Then only what the cut replaces, and half of that.
    for part in &sent[2..4] {
        assert!(body(part).contains("concise handoff"));
        assert!(body(part).contains(GOAL) && !body(part).contains("sample data"));
    }
    assert!(sent[3].plain.len() < sent[2].plain.len());
    assert!(body(&sent[4]).contains(GOAL));
    assert_eq!(body(&sent[4]).matches("sample data").count(), 2);
    assert!(sent[4].plain.len() < sent[1].plain.len());
}

#[tokio::test]
async fn immediate_words_cancel_the_old_summary_and_join_the_replacement_request() {
    let dir = tempfile::tempdir().unwrap();
    let (live, script, _) = start(
        &dir.path().join("chat"),
        Format::Messages,
        WINDOW,
        vec![Batch("one"), Hold, Text("new handoff"), Text("finished")],
    )
    .await;
    timeout(Duration::from_secs(2), script.entered.notified())
        .await
        .unwrap();
    live.say("urgent correction", Delivery::Immediate)
        .await
        .unwrap();
    let receipts = finish(live, 1).await;
    assert_eq!(receipts.len(), 4);
    let sent = script.sent.lock().unwrap();
    assert!(body(&sent[2]).contains("concise handoff"));
    assert!(body(&sent[2]).contains("urgent correction"));
    assert!(body(&sent[3]).contains("new handoff"));
    assert_eq!(body(&sent[3]).matches("urgent correction").count(), 1);
}

#[tokio::test]
async fn pending_siblings_stay_attached_to_their_interim_results() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (live, script, counts) = start(
            &dir.path().join("ask"),
            format,
            WINDOW,
            vec![Batch("open"), Text("handoff"), Hold],
        )
        .await;
        let mut events = live.events();
        timeout(Duration::from_secs(3), async {
            for _ in 0..2 {
                assert!(matches!(
                    next_action(&mut events).await,
                    EventKind::Question { .. }
                ));
            }
            live.say("more work ".repeat(510), Delivery::Immediate)
                .await
                .unwrap();
            script.entered.notified().await;
            live.stop().await.unwrap();
            live.close().await.unwrap();
        })
        .await
        .unwrap();
        let sent = script.sent.lock().unwrap();
        assert!(sent[0].is_continued_by(&sent[1]));
        assert!(body(&sent[2]).contains("Awaiting a later result for call"));
        assert!(body(&sent[2]).contains("open-sibling"));
        assert_eq!(body(&sent[2]).matches(PENDING_RESULT).count(), 2);
        assert!(body(&sent[2]).contains("more work"));
        assert!(!body(&sent[2]).contains(GOAL));
        assert_eq!(counts.launches.load(SeqCst), 0);
    }
}

#[tokio::test]
async fn a_tool_answer_to_a_summary_never_reaches_the_hands_or_becomes_an_extract() {
    for window in [WINDOW, None] {
        let dir = tempfile::tempdir().unwrap();
        let mut steps = vec![Batch("one")];
        if window.is_none() {
            steps.push(Long);
        }
        steps.push(Batch("forbidden"));
        if window.is_some() {
            steps.push(Text("finished"));
        }
        let (live, _, counts) =
            start(&dir.path().join("chat"), Format::Messages, window, steps).await;
        let mut events = live.events();
        timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { why, answer } => {
                        if window.is_some() {
                            assert_eq!(why, "Answer");
                            assert_eq!(answer.as_deref(), Some("finished"));
                        } else {
                            assert_eq!(why, "ModelFailed");
                        }
                        break;
                    }
                    EventKind::Shortened { .. } => panic!("invalid summary accepted"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 2);
    }
}

#[tokio::test]
async fn recovery_after_synced_cut_before_compacted_never_repeats_the_cut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (live, _, _) = start(
        &path,
        Format::Messages,
        None,
        vec![Batch("one"), Long, Text("synced summary"), Text("finished")],
    )
    .await;
    finish(live, 1).await;
    let bytes = fs::read_to_string(&path).unwrap();
    let mut prefix = String::new();
    for line in bytes.split_inclusive('\n') {
        prefix.push_str(line);
        if line.contains("synced summary") {
            assert!(line.contains("used"));
            break;
        }
    }
    assert!(prefix.len() < bytes.len());
    let crash = dir.path().join("crash");
    fs::write(&crash, prefix).unwrap();
    let (live, script, counts) =
        start(&crash, Format::Messages, None, vec![Text("finished")]).await;
    let receipts = finish(live, 1).await;
    assert_eq!(receipts.len(), 4);
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert!(body(&script.sent.lock().unwrap()[0]).contains("synced summary"));
}

#[tokio::test]
async fn stop_discards_summary_and_boundary_words_survive_a_live_summary() {
    for stop in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (live, script, _) = start(
            &dir.path().join("chat"),
            Format::Messages,
            WINDOW,
            vec![Batch("one"), Hold, Text("normal"), Text("finished")],
        )
        .await;
        timeout(Duration::from_secs(2), script.entered.notified())
            .await
            .unwrap();
        assert!(body(&script.sent.lock().unwrap()[1]).contains("concise handoff"));
        if stop {
            assert_eq!(
                timeout(Duration::from_secs(1), live.stop())
                    .await
                    .unwrap()
                    .unwrap(),
                psys_runtime::Stopped::Stopped
            );
            live.close().await.unwrap();
            let mut events = live.events_after(0);
            let mut receipts = 0;
            while let Some(e) = events.recv().await {
                assert!(!matches!(e.kind, EventKind::Shortened { .. }));
                receipts += usize::from(matches!(e.kind, EventKind::Used(_)));
            }
            assert_eq!(receipts, 2);
        } else {
            live.say("later words", Delivery::Boundary).await.unwrap();
            script.release.notify_one();
            let mut events = live.events();
            timeout(Duration::from_secs(4), async {
                loop {
                    if let EventKind::Ended { answer, .. } = events.recv().await.unwrap().kind {
                        assert_eq!(answer.as_deref(), Some("finished"));
                        break;
                    }
                }
            })
            .await
            .unwrap();
            live.close().await.unwrap();
            let sent = script.sent.lock().unwrap();
            assert!(sent[2].is_continued_by(&sent[3]));
            assert!(body(&sent[3]).contains("later words"));
        }
    }
}

#[tokio::test]
async fn every_synced_prefix_of_the_run_reaches_the_same_single_handoff() {
    let dir = tempfile::tempdir().unwrap();
    for format in FORMATS {
        for window in [WINDOW, None] {
            let original = dir.path().join(format!("{format:?}-{window:?}"));
            let mut steps = vec![Batch("one")];
            if window.is_none() {
                steps.push(Long);
            }
            steps.extend([Text("durable handoff"), Text("finished")]);
            let (live, script, _) = start(&original, format, window, steps).await;
            let expected = finish(live, 1).await;
            let sent = script.sent.lock().unwrap().clone();
            let mut prior: Option<&Wire> = None;
            assert_eq!(sent.len(), expected.len());
            for (wire, receipt) in sent.iter().zip(&expected) {
                if let Some(previous) = prior {
                    assert_eq!(previous.is_continued_by(wire), receipt.reset.is_none());
                }
                if !receipt.rejected {
                    prior = Some(wire);
                }
            }
            let journal = fs::read_to_string(original).unwrap();
            let mut prefix = String::new();
            for (n, line) in journal.split_inclusive('\n').enumerate() {
                prefix.push_str(line);
                // Opening alone has no user task to resume.
                if !prefix.contains(GOAL) {
                    continue;
                }
                let path = dir.path().join(format!("{format:?}-{window:?}-{n}"));
                fs::write(&path, &prefix).unwrap();
                let mut steps = vec![];
                if !prefix.contains("one-sibling") {
                    steps.push(Batch("one"));
                }
                if window.is_none() && !prefix.contains("too_long") {
                    steps.push(Long);
                }
                if !prefix.contains("durable handoff") {
                    steps.push(Text("durable handoff"));
                }
                if !prefix.contains("finished") {
                    steps.push(Text("finished"));
                }
                let (live, _, _) = start(&path, format, window, steps).await;
                let resumed = finish(live, 1).await;
                assert_eq!(resumed.len(), expected.len(), "{path:?}");
                for (old, new) in expected.iter().zip(&resumed) {
                    assert_eq!(
                        (old.front, old.reset, old.rejected),
                        (new.front, new.reset, new.rejected),
                        "{path:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn kill_during_or_after_summary_replays_one_cut() {
    const CHILD: &str = "PSYCHE_SUMMARY_DEATH";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = Path::new(&path);
        let scenario = path.file_name().unwrap().to_str().unwrap();
        let format = if scenario.starts_with("messages") {
            Format::Messages
        } else {
            Format::Responses
        };
        let window = if scenario.contains("refusal") {
            None
        } else {
            WINDOW
        };
        let mut steps = vec![Batch("one")];
        if window.is_none() {
            steps.push(Long);
        }
        if scenario.ends_with("after") {
            steps.push(Text("survives"));
        }
        steps.push(Die);
        let (live, _, _) = start(path, format, window, steps).await;
        finish(live, 1).await;
        panic!("expected process death");
    }
    for format in FORMATS {
        for window in [None, WINDOW] {
            for after in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let provider = if format == Format::Messages {
                    "messages"
                } else {
                    "responses"
                };
                let trigger = if window.is_none() {
                    "refusal"
                } else {
                    "automatic"
                };
                let phase = if after { "after" } else { "during" };
                let path = dir.path().join(format!("{provider}-{trigger}-{phase}"));
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "compaction::kill_during_or_after_summary_replays_one_cut",
                    ])
                    .env(CHILD, &path)
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(86));
                let mut steps = vec![];
                if !after {
                    steps.push(Text("survives"));
                }
                steps.push(Text("finished"));
                let (live, script, counts) = start(&path, format, window, steps).await;
                finish(live, 1).await;
                assert_eq!(counts.launches.load(SeqCst), 0);
                assert!(body(script.sent.lock().unwrap().last().unwrap()).contains("survives"));
            }
        }
    }
}

#[tokio::test]
async fn retention_advice_cannot_drop_the_hosts_outstanding_review() {
    use psys_runtime::advice::{Advisor, Context, Warning};
    use psys_runtime::compact::{RetentionCandidate, RetentionScore, Unfinished};
    struct Rank(AtomicUsize);
    impl Advisor for Rank {
        fn retention(&self, _: Context<'_>, _: &RetentionCandidate) -> Option<u8> {
            Some(0)
        }
        fn ranked(&self, context: Context<'_>, scores: &[RetentionScore]) {
            assert_eq!(context.session, &key());
            assert!(
                scores
                    .iter()
                    .any(|s| s.value == 0 && s.first <= context.through)
            );
            self.0.fetch_add(1, SeqCst);
        }
        fn warn(&self, _: Context<'_>, warning: Warning) {
            panic!("{warning:?}")
        }
    }
    for (window, steps) in [
        (
            WINDOW,
            vec![Batch("one"), Text("All done"), Text("finished")],
        ),
        (
            None,
            vec![Batch("one"), Long, Text("All done"), Text("finished")],
        ),
        (None, vec![Batch("one"), Long, Long, Text("finished")]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, script, _) = fixture(
            &dir.path().join("chat"),
            Scenario {
                format: Format::Messages,
                steps: Mutex::new(steps.into()),
                sent: Mutex::default(),
                entered: Notify::new(),
                release: Notify::new(),
            },
            false,
        );
        let rank = Arc::new(Rank(AtomicUsize::new(0)));
        parts.advisor = Some(rank.clone());
        parts.context_window = window;
        parts.unfinished = Some(Arc::new(|cx| {
            assert_eq!(cx.session, &key());
            (
                50,
                vec![Unfinished {
                    obligation: "Get the other review".into(),
                    evidence: "Only one reply".into(),
                    from: vec![],
                    hold: true,
                }],
            )
        }));
        let live = Icarus::new(parts)
            .open(
                key(),
                opening("read"),
                How::Create,
                Some((GOAL.repeat(340), Delivery::Immediate)),
            )
            .await
            .unwrap();
        finish(live, 1).await;
        assert_eq!(rank.0.load(SeqCst), usize::from(window.is_some()));
        let sent = script.sent.lock().unwrap();
        let replay = body(sent.last().unwrap());
        assert!(replay.contains("Get the other review") && replay.contains("Only one reply"));
    }
}

/// Gives one lasting fact and one note that can never fit.
struct Lasting(AtomicUsize);

impl Plug<Shortening> for Lasting {
    fn name(&self) -> &str {
        "memory"
    }
    fn at<'a>(
        &'a self,
        _: &'a ShorteningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            self.0.fetch_add(1, SeqCst);
            let note = |text: String| Note {
                text,
                from: vec![],
                seen: Seen::ModelOnly,
            };
            Ok(vec![note("z".repeat(20_000)), note(FACT.into())])
        })
    }
}

const FACT: &str = "The person deploys on Fridays only.";

#[tokio::test]
async fn facts_and_open_work_stand_once_beside_each_summary_within_a_limit() {
    use psys_runtime::{advice::Unfinished, host::dispatch::Dispatcher};
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let steps = [
            Batch("one"),
            Text("handoff A"),
            Batch("two"),
            Text("handoff B"),
            Text("finished"),
        ];
        let (mut parts, script, _) = fixture(
            &dir.path().join("chat"),
            Scenario {
                format,
                steps: Mutex::new(steps.into()),
                sent: Mutex::default(),
                entered: Notify::new(),
                release: Notify::new(),
            },
            false,
        );
        parts.context_window = WINDOW;
        parts.plugs = Dispatcher::new(Plugs {
            shortening: vec![Box::new(Lasting(AtomicUsize::new(0)))],
            ..Default::default()
        })
        .unwrap();
        let asked = AtomicUsize::new(0);
        parts.unfinished = Some(Arc::new(move |_| {
            let task = |obligation: &str| Unfinished {
                obligation: obligation.into(),
                evidence: "e".repeat(5_000),
                from: vec![],
                hold: true,
            };
            // The second table is done before the second cut.
            let mut work = vec![task("Migrate the first table")];
            if asked.fetch_add(1, SeqCst) == 0 {
                work.push(task("Migrate the second table"));
            }
            work.extend((0..40).map(|_| task(&"o".repeat(700))));
            (100_000, work)
        }));
        let mut settings = opening("read");
        settings.format = format;
        let live = Icarus::new(parts)
            .open(
                key(),
                settings,
                How::Create,
                Some((GOAL.repeat(340), Delivery::Immediate)),
            )
            .await
            .unwrap();
        finish(live, 2).await;
        let sent = script.sent.lock().unwrap();
        let [first, second] = [body(&sent[2]), body(&sent[4])];
        for request in [first, second] {
            assert_eq!(request.matches(FACT).count(), 1);
            assert_eq!(request.matches("Migrate the first table").count(), 1);
            assert_eq!(request.matches("more unfinished items").count(), 1);
            assert!(!request.contains("zzz"));
            // An eighth of this small window, whatever the host offers.
            assert!(request.matches('e').count() < 2_000);
        }
        // The first cut already had no room for the second task.
        assert!(!second.contains("Migrate the second table"));
    }
}
