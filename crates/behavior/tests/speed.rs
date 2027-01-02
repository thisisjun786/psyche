// SPDX-License-Identifier: AGPL-3.0-only
//! How long the queue of news takes with a long past. Nobody judges, and the seat is in memory,
//! so the time is that of the engine:
//! `cargo test --release -p psys-behavior --test speed -- --ignored --nocapture`
#[path = "../../world/tests/support/mod.rs"]
mod fast;
mod support;

use fast::{Seat, src};
use psys_behavior::{
    contacts::{Policy, Room},
    host::Store,
    notices::{News, Notices},
};
use psys_outlets::{
    BoxFuture, Cancel,
    canon::Reality,
    commit::Unsure,
    seat::SessionSeat,
    seat_test::{Bench, block},
};
use std::{sync::Arc, time::Instant};
use support::{Desk, Script, Talk, owner, session};

const ROUNDS: usize = 7;

impl SessionSeat for Seat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Bench::withdraw(self, id);
        Box::pin(async { Ok(()) })
    }
}

fn news(n: u64) -> News {
    News {
        manner: Default::default(),
        key: format!("lab/doc-{n}/gist/1"),
        about: format!("lab/doc-{n}"),
        version: 1,
        title: format!("doc-{n}.md"),
        text: format!("The fee of document {n} rises to {n} euros from next month on."),
        address: format!("docs/{n}.md"),
        reality: Reality::Real,
        sources: vec![
            src(&format!("external/doc-{n}")),
            src(&format!("external/doc-{n}/lab/1")),
        ],
    }
}

fn time(name: &str, mut round: impl FnMut()) {
    round();
    let mut all: Vec<_> = (0..ROUNDS)
        .map(|_| {
            let start = Instant::now();
            round();
            start.elapsed().as_nanos() as f64 / 1e6
        })
        .collect();
    all.sort_by(f64::total_cmp);
    println!(
        "{name}: {:.3} ms (range {:.3} to {:.3}, {ROUNDS} runs)",
        all[ROUNDS / 2],
        all[0],
        all[ROUNDS - 1]
    );
}

#[test]
#[ignore = "a measurement"]
fn a_queue_with_a_long_past() {
    let desk = Desk::new();
    let store = Store::new(Arc::new(Seat::default()));
    let (host, talk) = (desk.host(), Arc::new(Talk::default()));
    let judges = Arc::new(Script::away());
    let policy = r#"{"cap":20,"window_ms":86400000,"first_gap_ms":1}"#;
    let room = Room::new(
        store.clone(),
        host.clone(),
        talk.clone(),
        judges.clone(),
        session("talk"),
        Policy::parse(policy).unwrap(),
    );
    let notices = Notices::new(
        store,
        host,
        talk,
        judges,
        session("talk"),
        owner(),
        Arc::new(room),
    );
    block(notices.open()).unwrap();
    let start = Instant::now();
    let mut count = 0;
    for waiting in [250, 1000, 2000] {
        for n in count..waiting {
            assert!(block(notices.offer(&news(n))).unwrap());
        }
        count = waiting;
        time(&format!("look/{waiting}"), || {
            assert_eq!(
                block(notices.waiting()).unwrap().len() as u64,
                waiting,
                "not all was read"
            );
        });
        time(&format!("offer_again/{waiting}"), || {
            assert!(!block(notices.offer(&news(3))).unwrap());
        });
        let (said, cancel) = (src("said"), Cancel::default());
        time(&format!("ordinary_message/{waiting}"), || {
            block(notices.heard(&said, "Fix the test that runs daily", &cancel)).unwrap();
        });
    }
    println!("all_offers: {} ms (1 run)", start.elapsed().as_millis());
}
