// SPDX-License-Identifier: AGPL-3.0-only
//! No plugs. Count releases at the worker, including across a restart.
use super::*;
use interruptions::{scenarios::scenario, settings};

struct Withdraw(Arc<Counts>);

impl Rules for Withdraw {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        // The host no longer has a decision after the first worker was prepared.
        (call.act.id != 0 || self.0.launches.load(SeqCst) == 0).then_some(true)
    }
}

async fn batch(
    tools: &'static [&'static str],
    calls: &'static [&'static [&'static str]],
    withdraw: bool,
) -> (Vec<Outcome>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, counts) = scenario(&path, calls, false);
    if withdraw {
        parts.gate = Gate::new(Box::new(Withdraw(counts.clone())));
    }
    let live = Icarus::new(parts)
        .open(
            key(),
            settings(tools),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    let mut results = vec![];
    loop {
        match next_action(&mut events).await {
            EventKind::ToolEnded { how, .. } => results.push(how),
            EventKind::Ended { .. } => break,
            EventKind::ToolStarted { .. } => {}
            other => panic!("unexpected event {other:?}"),
        }
    }
    live.close().await.unwrap();
    let released = counts.ledger.lock().unwrap().clone();
    (results, released)
}

#[tokio::test]
async fn no_decision_at_release_keeps_the_worker_closed_without_plugs() {
    let (results, released) = batch(&["send", "read"], &[&["send", "read"]], true).await;
    assert_eq!(results[0], Outcome::Blocked);
    assert_eq!(released, ["read"]);
}

#[tokio::test]
async fn revocation_blocks_the_follow_up_but_not_an_independent_grant() {
    let (results, released) = batch(
        &["send", "follow_up"],
        &[&["send", "follow_up", "send"]],
        true,
    )
    .await;
    assert_eq!(results, [Outcome::Blocked, Outcome::Blocked, Outcome::Done]);
    assert_eq!(released, ["send"]);
}

#[tokio::test]
async fn accepting_duplicate_risk_after_a_crash_is_not_permission_to_send() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, counts) = scenario(&path, &[&["notify"]], false);
        let live = Icarus::new(parts)
            .open(
                key(),
                opening("notify"),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        live.close().await.unwrap();
        assert_eq!(counts.releases.load(SeqCst), 1);

        // The worker saved this prefix after its launch synced, before reporting.
        let crash = path.with_extension("crash");
        let (parts, counts) = scenario(&crash, &[&["notify"]], false);
        let live = Icarus::new(parts)
            .open(key(), opening("notify"), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                how: Outcome::Unknown,
                ..
            }
        ));
        assert_eq!(counts.checks.load(SeqCst), 1);
        let EventKind::Question {
            id,
            reason: Reason::Unknown,
            ..
        } = next_action(&mut events).await
        else {
            panic!("missing uncertainty check")
        };
        assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: true }
        );
        let question = next_action(&mut events).await;
        assert_eq!(counts.releases.load(SeqCst), 0);
        let EventKind::Question {
            id: fresh,
            reason: Reason::RetryPermission,
            ..
        } = question
        else {
            panic!("expected fresh permission, got {question:?}")
        };
        assert_ne!(id, fresh);
        live.close().await.unwrap();
        // Reopening between decisions must retain only the outstanding prompt.
        let (parts, counts) = scenario(&crash, &[], false);
        let live = Icarus::new(parts)
            .open(key(), opening("notify"), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        assert_eq!(next_action(&mut events).await, question);
        assert_eq!(counts.releases.load(SeqCst), 0);
        assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Late));
        assert_eq!(live.answer(fresh, Decision::Yes).await, Ok(Status::Taken));
        loop {
            match next_action(&mut events).await {
                EventKind::Ended { .. } => break,
                EventKind::Question { .. } => panic!("asked again after fresh consent"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert_eq!(counts.releases.load(SeqCst), 1);
    })
    .await
    .unwrap();
}

struct Personal;

impl Rules for Personal {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }

    fn in_persons_name(&self, _: &SessionKey, call: &Call) -> bool {
        call.tool == "send"
    }

    fn may_resume(&self, _: &SessionKey, _: &Call) -> bool {
        true
    }
}

#[tokio::test]
async fn even_identical_personal_sends_need_separate_final_answers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, counts) = scenario(&path, &[&["send", "send"]], false);
    parts.gate = Gate::new(Box::new(Personal));
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    let mut questions = vec![];
    for expected in [0, 1] {
        let EventKind::Question {
            id,
            call,
            reason: Reason::Permission,
            ..
        } = next_action(&mut events).await
        else {
            panic!("expected an exact draft")
        };
        assert_eq!(call.act.id, expected);
        assert_eq!(call.args, ARGS);
        questions.push(id);
    }
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert_eq!(
        live.answer(questions[0], Decision::Yes).await,
        Ok(Status::Taken)
    );
    assert_eq!(
        live.answer(questions[0], Decision::Yes).await,
        Ok(Status::Late)
    );
    assert_eq!(
        live.answer(questions[1], Decision::No).await,
        Ok(Status::Taken)
    );
    while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
    live.close().await.unwrap();
    assert_eq!(counts.releases.load(SeqCst), 1);

    // Even an explicit standing grant cannot revive a personal confirmation.
    let prefix = fs::read_to_string(path.with_extension("crash")).unwrap();
    fs::write(&path, renew::through(&prefix, "yes")).unwrap();
    let (mut parts, counts) = scenario(&path, &[], false);
    parts.gate = Gate::new(Box::new(Personal));
    let live = Icarus::new(parts)
        .open(key(), opening("send"), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        match next_action(&mut events).await {
            EventKind::Question {
                call,
                reason: Reason::Permission,
                ..
            } if call.act.id == 0 => break,
            EventKind::Question { .. } => {}
            other => panic!("expected fresh permission, got {other:?}"),
        }
    }
    live.close().await.unwrap();
    assert_eq!(counts.releases.load(SeqCst), 0);
}

#[tokio::test]
async fn a_confirmed_prerequisite_allows_its_follow_up_and_unclear_work_waits() {
    const CALLS: &[&str] = &["send", "follow_up", "unclear"];
    let (outcomes, released) = batch(CALLS, &[CALLS], false).await;
    assert_eq!(outcomes, [Outcome::Done, Outcome::Done, Outcome::Blocked]);
    assert_eq!(released, ["send", "follow_up"]);
}

#[tokio::test]
async fn stop_during_receipt_sync_keeps_the_worker_closed() {
    stop_at_receipt(0).await;
}

#[tokio::test]
async fn a_full_command_queue_cannot_delay_the_stop_signal() {
    stop_at_receipt(64).await;
}

async fn stop_at_receipt(queued: u64) {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let (parts, counts) = scenario(&dir.path().join("chat"), &[&["send"]], false);
        counts.pause_at_receipt.store(true, SeqCst);
        let live = Icarus::new(parts)
            .open(
                key(),
                opening("send"),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        counts.first_started.notified().await;
        let mut requests = vec![];
        for n in 0..queued {
            let mut request = Box::pin(live.take_back(MessageId(1000 + n)));
            // Queue each request without letting the writer finish its append.
            tokio::select! {
                biased;
                _ = &mut request => panic!("writer was not held"),
                _ = std::future::ready(()) => {}
            }
            requests.push(request);
        }
        let (stopped, ()) =
            tokio::join!(biased; live.stop(), async { counts.last_finished.notify_one() });
        assert_eq!(stopped, Ok(psyche_runtime::Stopped::Stopped));
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);
        assert_eq!(counts.releases.load(SeqCst), 0);
    })
    .await
    .unwrap();
}
