// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
#[path = "scenarios.rs"]
pub(super) mod scenarios;
use psys_outlets::outlets::Plugs;
use psys_runtime::{Live, host::dispatch::Dispatcher};
use scenarios::{BatchNote, scenario};

#[path = "after.rs"]
mod after;

pub(super) fn settings(tools: &[&str]) -> Opening {
    let mut settings = opening(tools[0]);
    for name in &tools[1..] {
        settings.tools.extend(opening(name).tools);
        settings.grant.tools.push((*name).into());
    }
    settings
}

async fn start(parts: Parts, tools: &[&str]) -> (Live, Events) {
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(tools), How::Create, first)
        .await
        .unwrap();
    let events = live.events();
    (live, events)
}

async fn ended(events: &mut Events, id: &str, how: Outcome) {
    assert_eq!(
        next_action(events).await,
        EventKind::ToolEnded {
            call_id: id.into(),
            how,
        }
    );
}

async fn answer(events: &mut Events) -> String {
    match next_action(events).await {
        EventKind::Ended {
            answer: Some(text), ..
        } => text,
        other => panic!("expected an answer, got {other:?}"),
    }
}

const READS: &[&str] = &["read_slow", "read"];

#[tokio::test]
async fn doubtful_tail_defers_a_read_before_an_unknown_outward_result() {
    timeout(Duration::from_secs(5), async {
        const TOOLS: &[&str] = &["read", "send"];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, _) = scenario(&path, &[TOOLS], false);
        let (live, mut events) = start(parts, TOOLS).await;
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        live.close().await.unwrap();
        super::doubtful::damage(&path, r#"\"launched\":"#);
        let (parts, counts) = scenario(&path, &[], false);
        let live = Icarus::new(parts)
            .open(key(), settings(TOOLS), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        ended(&mut events, "b_0", Outcome::Unknown).await;
        assert!(matches!(next_action(&mut events).await,
            EventKind::ToolStarted { call_id, .. } if call_id == "a_0"));
        ended(&mut events, "a_0", Outcome::Done).await;
        answer(&mut events).await;
        live.close().await.unwrap();
        assert_eq!(counts.releases.load(SeqCst), 1);
        let journal = fs::read_to_string(path).unwrap();
        let batch = journal
            .lines()
            .find(|line| line.contains("settled_tail"))
            .unwrap();
        assert!(batch.contains(r#"\"kind\":\"pending\""#));
        assert!(batch.contains(r#"\"kind\":\"tool_result\""#));
        assert!(journal.contains(r#"\"kind\":\"late_tool\""#));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn boundary_after_ask_before_question_preserves_the_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chat");
    const ONE: &[&str] = &["read"];
    timeout(Duration::from_secs(5), async {
        let (parts, _) = scenario(&file, &[ONE], true);
        let (live, mut events) = start(parts, ONE).await;
        let mut question = next_action(&mut events).await;
        let EventKind::Question { id: original, .. } = &mut question else {
            panic!("missing permission question");
        };
        live.close().await.unwrap();

        // Older writers could stop after Ask inside today's atomic batch.
        let journal = FileStore::open(&file)
            .unwrap()
            .open(key())
            .await
            .unwrap()
            .lines;
        let ask = journal
            .iter()
            .position(|line| line.0.contains(r#""event":"ask""#))
            .unwrap();
        let prefix = &journal[..=ask];
        assert!(prefix.len() < journal.len());
        assert!(
            prefix
                .iter()
                .all(|line| !line.0.contains(r#""kind":"question""#))
        );
        let crash = dir.path().join("crash");
        let store = FileStore::open(&crash).unwrap();
        let mut opened = store.open(key()).await.unwrap();
        store.append(&mut opened.writer, 0, prefix).await.unwrap();
        drop(store);
        let (parts, counts) = scenario(&crash, &[], true);
        let first = Some(("reopened".into(), Delivery::Boundary));
        let resumed = Icarus::new(parts)
            .open(key(), settings(ONE), How::Resume, first)
            .await
            .unwrap();
        let mut events = resumed.events();
        let mut recovered = events.recv().await.unwrap();
        while matches!(recovered.kind, EventKind::Placed { .. }) {
            recovered = events.recv().await.unwrap();
        }
        let id = QuestionId(recovered.seq.unwrap());
        assert!(id.0 > resumed.opened_at());
        assert_ne!(id, *original);
        *original = id;
        assert_eq!(recovered.kind, question);
        assert_eq!(resumed.answer(id, Decision::No).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: false }
        );
        ended(&mut events, "a_0", Outcome::Blocked).await;
        assert!(answer(&mut events).await.contains("reopened"));
        assert_eq!(counts.launches.load(SeqCst), 0);
        resumed.close().await.unwrap();
    })
    .await
    .expect("permission recovery stalled");
}

async fn pending_read(path: &Path) -> (Live, Events, Arc<Counts>, QuestionId) {
    let (parts, counts) = scenario(path, &[READS], true);
    let (live, mut events) = start(parts, READS).await;
    counts.first_started.notified().await;
    assert!(matches!(
        next_action(&mut events).await,
        EventKind::ToolStarted { call_id, .. } if call_id == "a_0"
    ));
    let EventKind::Question {
        id,
        call_id,
        reason: Reason::Permission,
        ..
    } = next_action(&mut events).await
    else {
        panic!("expected permission for the second read");
    };
    assert_eq!(call_id, "b_0");
    (live, events, counts, id)
}

#[tokio::test]
async fn declining_a_later_read_waits_for_the_running_read_to_report_first() {
    let dir = tempfile::tempdir().unwrap();
    timeout(Duration::from_secs(5), async {
        let (live, mut events, counts, id) = pending_read(&dir.path().join("chat")).await;
        assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
        counts.last_finished.notify_one();
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: false }
        );
        ended(&mut events, "a_0", Outcome::Done).await;
        ended(&mut events, "b_0", Outcome::Blocked).await;
        answer(&mut events).await;
        assert_eq!(counts.launches.load(SeqCst), 1);
        live.close().await.unwrap();
    })
    .await
    .expect("declining the later read stalled");
}

#[tokio::test]
async fn resumed_denial_of_an_approved_read_follows_the_restarted_older_read() {
    struct ChangedPolicy {
        denied: std::sync::atomic::AtomicBool,
    }
    impl Rules for ChangedPolicy {
        fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
            if call.tool == "read" {
                assert!(said_yes);
                self.denied.store(true, SeqCst);
                return Some(false);
            }
            assert!(
                self.denied.load(SeqCst),
                "approved read must be judged first"
            );
            Some(true)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timeout(Duration::from_secs(5), async {
        let (live, mut events, counts, id) = pending_read(&path).await;
        assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: true }
        );
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);

        let (mut parts, resumed_counts) = scenario(&path, &[], false);
        parts.gate = Gate::new(Box::new(ChangedPolicy {
            denied: Default::default(),
        }));
        let resumed = Icarus::new(parts)
            .open(key(), settings(READS), How::Resume, None)
            .await
            .unwrap();
        let mut events = resumed.events();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { call_id, .. } if call_id == "a_0"
        ));
        resumed_counts.first_started.notified().await;
        resumed_counts.last_finished.notify_one();
        ended(&mut events, "a_0", Outcome::Done).await;
        ended(&mut events, "b_0", Outcome::Blocked).await;
        assert_eq!(answer(&mut events).await, "go");
        assert_eq!(resumed_counts.launches.load(SeqCst), 1);
        resumed.close().await.unwrap();
    })
    .await
    .expect("rejudging an approved sibling on resume stalled");
}

#[tokio::test]
async fn stopping_closes_an_open_question_and_allows_shortening_before_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, counts) = scenario(&dir.path().join("chat"), &[&["read"]], true);
    timeout(Duration::from_secs(5), async {
        let (live, mut events) = start(parts, &["read"]).await;
        let EventKind::Question { id, .. } = next_action(&mut events).await else {
            panic!("expected a question before stop");
        };
        assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
        let mut closures = Vec::new();
        loop {
            match next_action(&mut events).await {
                EventKind::QuestionClosed { id, yes } => closures.push((id, yes)),
                EventKind::ToolEnded {
                    how: Outcome::Blocked,
                    ..
                } => {}
                EventKind::Ended { answer: None, .. } => break,
                other => panic!("unexpected stop event: {other:?}"),
            }
        }
        live.shorten("read cancelled".into()).await.unwrap();
        live.say("continue", Delivery::Immediate).await.unwrap();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Shortened { .. }
        ));
        let received = answer(&mut events).await;
        assert!(received.contains("read cancelled"));
        assert!(received.contains("continue"));
        assert_eq!(closures, [(id, false)]);
        assert_eq!(counts.launches.load(SeqCst), 0);
        live.close().await.unwrap();
    })
    .await
    .expect("request after shortening stalled");
}

#[tokio::test]
async fn repeating_a_cut_outward_action_in_a_new_run_requires_consent() {
    let dir = tempfile::tempdir().unwrap();
    const SEND: &[&str] = &["send_slow"];
    let (parts, counts) = scenario(&dir.path().join("chat"), &[SEND, SEND], false);
    timeout(Duration::from_secs(5), async {
        let (live, mut events) = start(parts, SEND).await;
        counts.first_started.notified().await;
        let EventKind::ToolStarted { call, .. } = next_action(&mut events).await else {
            panic!("expected the first send to launch");
        };
        assert_eq!(call.act.kind, Kind::Outward);
        assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
        ended(&mut events, "a_0", Outcome::Cut).await;
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { answer: None, .. }
        ));

        live.say("try again", Delivery::Immediate).await.unwrap();
        let EventKind::Question {
            id,
            call_id,
            call: retry,
            reason: Reason::Unknown,
            ..
        } = next_action(&mut events).await
        else {
            panic!("expected a question before repeating the stopped send");
        };
        assert_eq!(call_id, "a_1");
        assert_eq!(retry.tool, call.tool);
        assert_eq!(retry.args, call.args);
        assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: false }
        );
        ended(&mut events, "a_1", Outcome::Unknown).await;
        answer(&mut events).await;
        assert_eq!(counts.launches.load(SeqCst), 1);
        live.close().await.unwrap();
    })
    .await
    .expect("repeat after stop stalled");
}

#[tokio::test]
async fn interrupted_outward_batch_includes_the_blocked_sibling_in_the_after_note() {
    interrupted_batch(
        Effect::Happened,
        Outcome::Done,
        "send_slow Done, send Blocked",
    )
    .await;
    interrupted_batch(
        Effect::Unknown,
        Outcome::Unknown,
        "send_slow Unknown, send Blocked",
    )
    .await;
    interrupted_batch(
        Effect::DidNotHappen,
        Outcome::Blocked,
        "send_slow Blocked, send Blocked",
    )
    .await;
}

async fn interrupted_batch(effect: Effect, expected: Outcome, note: &str) {
    let dir = tempfile::tempdir().unwrap();
    const SENDS: &[&str] = &["send_slow", "send"];
    let (mut parts, _) = scenario(&dir.path().join("chat"), &[SENDS], false);
    let counts = Arc::new(Counts {
        checked_effect: Some(effect),
        ..Default::default()
    });
    parts.hands = Some(Arc::new(Hands {
        journal: dir.path().join("chat"),
        counts: counts.clone(),
    }));
    parts.plugs = Dispatcher::new(Plugs {
        acts_after: vec![Box::new(BatchNote)],
        ..Plugs::default()
    })
    .unwrap();
    timeout(Duration::from_secs(5), async {
        let (live, mut events) = start(parts, SENDS).await;
        counts.first_started.notified().await;
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { call_id, .. } if call_id == "a_0"
        ));
        live.say("change plans", Delivery::Immediate).await.unwrap();
        ended(&mut events, "a_0", expected).await;
        ended(&mut events, "b_0", Outcome::Blocked).await;
        let received = answer(&mut events).await;
        assert!(received.contains(note));
        assert_eq!(counts.checks.load(SeqCst), 1);
        assert!(received.contains("change plans"));
        assert_eq!(counts.launches.load(SeqCst), 1);
        live.close().await.unwrap();
    })
    .await
    .expect("interrupted outward batch stalled");
}
