// SPDX-License-Identifier: MIT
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

async fn batch(tools: &'static [&'static str]) -> (Vec<Outcome>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, counts) = scenario(&path, &[&["send", "notify", "read"]], false);
    parts.gate = Gate::new(Box::new(Withdraw(counts.clone())));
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
    let (results, released) = batch(&["send", "read"]).await;
    assert_eq!(results[0], Outcome::Blocked);
    assert_eq!(released, ["read"]);
}

#[tokio::test]
async fn revocation_blocks_the_follow_up_but_not_an_independent_grant() {
    let (results, released) = batch(&["send", "notify", "read"]).await;
    assert_eq!(results, [Outcome::Blocked, Outcome::Blocked, Outcome::Done]);
    assert_eq!(released, ["read"]);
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
            reason: Reason::Permission,
            ..
        } = question
        else {
            panic!("expected fresh permission, got {question:?}")
        };
        assert_ne!(id, fresh);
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
