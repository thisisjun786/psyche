// SPDX-License-Identifier: AGPL-3.0-only
//! How long one conversation takes to read beside the others of its owner. Files and
//! PostgreSQL run this as it is. To compare two versions, run their builds in turn.
use super::store::{create, exchange, key, open};
use psys_session_journal::Sessions;
use psys_types::Entry;
use std::time::{Duration, Instant};

type Read<'a> = (&'a str, &'a dyn Fn(&Sessions));

const ROUNDS: usize = 15;
const SIZES: [usize; 4] = [1, 10, 50, 200];

fn show(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let ms = |time: Duration| time.as_secs_f64() * 1e3;
    println!(
        "{what:<44} {:>9.3} ms  ({:.3} to {:.3}, {} rounds)",
        ms(times[times.len() / 2]),
        ms(times[0]),
        ms(times[times.len() - 1]),
        times.len()
    );
}

/// `settle` makes earlier writes as old as those of most conversations are, and
/// `fresh` opens the same journals as a new process does.
pub async fn measure(place: &str, db: &Sessions, settle: impl Fn(), fresh: impl Fn() -> Sessions) {
    let turns = std::env::var("PSYCHE_READ_TURNS").map_or(50, |n| n.parse().unwrap());
    let ask = "Compare this file with the one before, then run the build again. ".repeat(4);
    let answer = "It builds, and one import is not used. I can take it out if you like. ".repeat(8);
    let main = key("talk-0");
    let mut made = 0;
    for size in SIZES {
        while made < size {
            let mut session = create(db, key(&format!("talk-{made}"))).await;
            for turn in 0..turns {
                let ask = format!("{turn} {ask}");
                exchange(&mut session, &ask, &answer, None).await;
            }
            made += 1;
        }
        // The newest conversation withdraws the next message of the first one.
        let seq = 2 + 4 * SIZES.iter().position(|n| *n == size).unwrap() as u64;
        let from = key(&format!("talk-{}", size - 1));
        let mut last = open(db.resume(&from).unwrap(), from.clone(), 2)
            .await
            .unwrap();
        let trace = db.trace(&main).unwrap();
        let source = trace.source(&trace.items[seq as usize - 1], 0);
        last.record(Entry::Withdrawn { source }).await.unwrap();
        settle();

        let count = 1 + 4 * turns + usize::from(size == 1);
        let whole = |db: &Sessions| {
            let entries = db.entries(&main).unwrap();
            assert!(entries.items.len() >= count && entries.withdrawn.contains(&seq));
        };
        let history = |db: &Sessions| {
            let items = db.history(&main).unwrap();
            let gone = format!("{:?}", items[(seq as usize - 2) / 2].event);
            assert!(items.len() == 2 * turns && gone.contains(psys_session_journal::WITHDRAWN));
        };
        let current = |db: &Sessions| {
            assert!(db.current(&main).unwrap().items.len() >= count);
        };
        let timed = |db: &Sessions, read: &dyn Fn(&Sessions)| {
            let start = Instant::now();
            read(db);
            start.elapsed()
        };
        let label = |what: &str| format!("{place}, {size} x {turns} turns, {what}");
        show(
            &label("first entries"),
            (0..3).map(|_| timed(&fresh(), &whole)).collect(),
        );
        whole(db);
        let reads: [Read; 3] = [
            ("entries", &whole),
            ("history", &history),
            ("current", &current),
        ];
        for (what, read) in reads {
            show(&label(what), (0..ROUNDS).map(|_| timed(db, read)).collect());
        }
        // Somebody writes in another conversation before each read.
        let mut times = Vec::new();
        for _ in 0..5 {
            last.note("still here").await.unwrap();
            times.push(timed(db, &whole));
        }
        show(&label("entries after a write"), times);
    }
}
