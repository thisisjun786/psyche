// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const DAY: u64 = 24 * 60 * 60 * 1000;
/// 2026-04-01 09:00 UTC.
const DAY_90: u64 = 1_775_034_000_000;

#[tokio::test]
async fn every_line_is_recorded_at_the_time_of_the_given_clock() {
    let dir = Folder::new("clock");
    let db = Sessions::at(&dir.0);
    let time = Arc::new(AtomicU64::new(DAY_90));
    let clock = time.clone();
    let mut s = Session::open(
        key(),
        RunId(3),
        &Gate::new(Box::new(Deny)),
        db.create(&key()).unwrap(),
    )
    .await
    .unwrap()
    .with_clock(Arc::new(move || At(clock.load(SeqCst))));
    s.record(Entry::Opened(Box::new(settings(Format::Messages))))
        .await
        .unwrap();
    let cut = say(&mut s, 1, "on day 90").await;
    let fork = db.fork(&key(), cut, "copy").await.unwrap();
    time.store(DAY_90 + DAY, SeqCst);
    say(&mut s, 2, "on day 91").await;
    finish(&mut s).await;

    let lines = past_lines(&db, &key().name).await;
    assert_eq!(said(&lines), ["on day 90", "on day 91"]);
    let today = s.now().unwrap().0 / DAY;
    let yesterday: Vec<_> = lines
        .iter()
        .filter(|line| line.at.0 / DAY + 1 == today)
        .cloned()
        .collect();
    assert_eq!(said(&yesterday), ["on day 90"]);
    let date = |at: At| time::OffsetDateTime::from_unix_timestamp((at.0 / 1000) as i64).unwrap();
    assert_eq!(
        date(lines[0].at).to_string(),
        "2026-04-01 9:00:00.0 +00:00:00"
    );
    assert_eq!(
        date(lines[1].at).to_string(),
        "2026-04-02 9:00:00.0 +00:00:00"
    );

    // A withdrawal also marks the copy in a fork, which nobody has open.
    time.store(DAY_90 + 2 * DAY, SeqCst);
    let source = lines[0].source.clone();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(&[source]).await.unwrap();
    for key in [key(), fork] {
        let last = db.entries(&key).unwrap().items.pop().unwrap();
        assert!(matches!(last.event, Entry::Withdrawn { .. }), "{last:?}");
        assert_eq!(last.at, At(DAY_90 + 2 * DAY));
    }
}

#[tokio::test]
async fn without_a_clock_lines_are_recorded_in_real_time() {
    let now = || {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        At(since.as_millis() as u64)
    };
    let dir = Folder::new("clock-default");
    let db = Sessions::at(&dir.0);
    let before = now();
    db.create(&key()).unwrap();
    let mut s = resume(&db, &key()).await;
    s.record(Entry::Opened(Box::new(settings(Format::Messages))))
        .await
        .unwrap();
    say(&mut s, 1, "now").await;
    let after = now();
    for item in s.items().unwrap() {
        assert!(before <= item.at && item.at <= after);
    }
}
