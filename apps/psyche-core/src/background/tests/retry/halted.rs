// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_outlets::commit::RecordReader;

fn unreadable(_: u64) -> Result<Piece, ModelError> {
    Ok(Piece::Block(Block::Image {
        mime: "image/png".into(),
        base64: String::new(),
    }))
}

async fn exhaust(journal: &Journal, attempts: u64) {
    for i in 1..=attempts {
        assert_eq!(journal.calls(), i);
        journal.wall.fetch_add(LEASE_MS + 1000, Ordering::SeqCst);
        tokio::time::advance(Duration::from_millis(LEASE_MS + 1000)).await;
        settle().await;
    }
}

async fn reopen(
    journal: &mut Journal,
    slots: u64,
    answer: fn(u64) -> Result<Piece, ModelError>,
) -> Background {
    journal.seat = Arc::new(FileSeat::open(journal._dir.path().join("seat")).unwrap());
    journal.model = Arc::new(Script {
        calls: AtomicU64::new(0),
        answer,
    });
    let mut bg = Background::new(false);
    bg.launch::<true>(
        &Handle::current(),
        Arc::new(PrivateHost::new(journal.model.clone(), 64)),
        journal.seat.clone(),
        journal.owner.clone(),
        journal.world(slots),
        Time(journal.wall.clone()),
    );
    settle().await;
    bg
}

async fn halted() -> Journal {
    let journal = Journal::new(unreadable);
    let bg = journal.start(3, false).await;
    exhaust(&journal, 9).await;
    assert!(bg.jobs[0].is_finished());
    bg.finish(false).await;
    assert!(
        journal
            .seat
            .halted("world", &journal.owner)
            .await
            .unwrap()
            .is_some()
    );
    journal
}

#[tokio::test(start_paused = true)]
async fn reopening_a_halted_journal_only_asks_for_new_work() {
    let mut journal = halted().await;
    let before = journal
        .seat
        .done("world", &journal.owner, 0, 9)
        .await
        .unwrap();
    assert_eq!(before.len(), 3);
    let bg = reopen(&mut journal, 4, |_| Ok(entry())).await;
    bg.finish(false).await;
    assert_eq!(journal.calls(), 1);
    let after = journal
        .seat
        .done("world", &journal.owner, 0, 9)
        .await
        .unwrap();
    assert_eq!(after.len(), 4);
    assert_eq!(&after[..3], before);
}

#[tokio::test(start_paused = true)]
async fn three_more_give_ups_stop_the_reopened_worker() {
    let mut journal = halted().await;
    let bg = reopen(&mut journal, 6, unreadable).await;
    exhaust(&journal, 9).await;
    assert!(bg.jobs[0].is_finished());
    bg.finish(false).await;
    assert_eq!(journal.calls(), 9);
    let keys = journal
        .seat
        .halted("world", &journal.owner)
        .await
        .unwrap()
        .unwrap();
    let rows = journal
        .seat
        .read("world", &journal.owner, 0, 9)
        .await
        .unwrap();
    assert_eq!(rows.len(), 6);
    for (row, key) in rows[3..].iter().zip(keys) {
        assert_eq!(row.key, key);
        assert_eq!(row.proposal.kind, "world_give_up");
    }
}

#[tokio::test(start_paused = true)]
async fn startup_preserves_a_partial_give_up_streak() {
    let mut journal = Journal::new(unreadable);
    let bg = journal.start(2, false).await;
    exhaust(&journal, 6).await;
    bg.finish(false).await;
    assert_eq!(journal.done().await, 2);
    assert!(
        journal
            .seat
            .halted("world", &journal.owner)
            .await
            .unwrap()
            .is_none()
    );

    // An unconditional resume would erase the first two give-ups.
    let bg = reopen(&mut journal, 3, unreadable).await;
    exhaust(&journal, 3).await;
    assert!(bg.jobs[0].is_finished());
    bg.finish(false).await;
    assert_eq!(journal.done().await, 3);
    assert!(
        journal
            .seat
            .halted("world", &journal.owner)
            .await
            .unwrap()
            .is_some()
    );
}
