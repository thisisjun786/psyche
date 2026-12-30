// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[tokio::test]
async fn deferred_parent_rechecks_its_interrupted_child_without_restarting_it() {
    let format = Format::Messages;
    worker_process(format).await;
    let dir = tempfile::tempdir().unwrap();
    kill_worker(
        dir.path(),
        "unconfirmed::deferred::deferred_parent_rechecks_its_interrupted_child_without_restarting_it",
    );
    let db = Sessions::at(dir.path());
    let history = || db.entries(&parent()).unwrap().items;
    let before = history();
    let child = before
        .iter()
        .find_map(|item| match &item.event {
            Entry::ChildStarted(start) => Some(start.child.clone()),
            _ => None,
        })
        .unwrap();
    let state = Arc::new(State::default());
    let mut parts = parts(dir.path(), format, &state);
    parts.auto_resume = false;
    let app = Icarus::new(parts);
    let open = || app.open(parent(), opening(dir.path(), format), Open::Resume, None);
    let live = open().await.unwrap();
    assert_eq!(
        live.say("change course", Delivery::Immediate).await,
        Err(Error::Busy)
    );
    assert_eq!(history(), before);
    assert_eq!(state.child_opens.load(SeqCst), 0);
    assert_eq!(state.checks.load(SeqCst), 0);

    // Until the worker is gone, even repeated stops cannot claim success
    // or discard the receipt a later writer will need.
    for _ in 0..2 {
        assert!(
            matches!(live.stop().await, Ok(Report::StillRunning(ref acts)) if acts.len() == 1 && acts[0].kind == Kind::Child)
        );
        assert!(
            !history()
                .iter()
                .any(|i| matches!(i.event, Entry::ChildSettled(_) | Entry::Ended { .. }))
        );
    }
    live.close().await.unwrap();
    state.gone.store(true, SeqCst);
    let live = open().await.unwrap();
    assert_eq!(live.stop().await, Ok(Report::Stopped));
    live.close().await.unwrap();
    assert!(state.confirmed.load(SeqCst));
    assert_eq!(state.launches.load(SeqCst), 0);
    assert_eq!(state.model_calls.load(SeqCst), 0);
    assert_eq!(db.entries(&child).unwrap().launches.len(), 1);
    let after = history();
    assert!(after.starts_with(&before));
    let stops: Vec<_> = after
        .iter()
        .filter_map(|i| match &i.event {
            Entry::ChildSettled(end) => Some(end.how),
            _ => None,
        })
        .collect();
    assert_eq!(stops, [ChildHow::Cut]);
    assert!(
        matches!(&after.last().unwrap().event, Entry::Ended {why, answer: None} if why == "Stopped")
    );
}
