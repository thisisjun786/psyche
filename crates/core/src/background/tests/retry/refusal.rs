// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

#[tokio::test(start_paused = true)]
async fn shutdown_leaves_a_refused_claim_pending_after_backoff() {
    let journal = Journal::new(|_| Err(ModelError::Refused("policy".into())));
    let bg = journal.start(1, true).await;
    journal.wall.fetch_add(2_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    assert!(!bg.jobs[0].is_finished());
    bg.wake.send(()).unwrap();
    settle().await;
    let start = Instant::now();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(journal.calls(), 1);
    assert_eq!(journal.done().await, 0);
}

#[tokio::test(start_paused = true)]
async fn a_replacement_lease_still_drains_after_a_refusal() {
    let journal = Journal::new(|call| {
        if call == 1 {
            Err(ModelError::Refused("policy".into()))
        } else {
            Ok(entry())
        }
    });
    let bg = journal.start(1, true).await;
    journal.wall.fetch_add(2_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;

    // Another holder takes the expired claim before our sleeping job wakes.
    let now = At(START + 240_000);
    journal.wall.store(now.0, Ordering::SeqCst);
    let Some(Todo::Ask(step, _)) = journal.world(1).next(&journal.owner, now).await.unwrap() else {
        panic!("expected an unfinished journal entry")
    };
    assert!(matches!(
        journal.seat.claim(step, now, 5000, 3).await.unwrap(),
        Claimed::Yours(_)
    ));
    bg.wake.send(()).unwrap();
    settle().await;
    let start = Instant::now();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert_eq!(journal.calls(), 2);
    assert_eq!(journal.done().await, 1);
}
