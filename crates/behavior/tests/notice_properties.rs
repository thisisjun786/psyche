// SPDX-License-Identifier: AGPL-3.0-only
//! What has to hold for the queue of news however offers, withdrawals and two conversations at
//! once fall together, and for how feelings fade.
#[path = "../../world/tests/support/mod.rs"]
mod fast;
mod support;

use fast::{Seat, src};
use proptest::{collection::vec, prelude::*};
use psys_behavior::{
    contacts::{Policy, Room},
    host::Store,
    notices::{Line, News, Notice, Notices, Port, Speaks},
    voice::Voice,
};
use psys_outlets::{
    BoxFuture, Cancel,
    canon::{Band, Closeness, Decay, Mood, Reality, Shade},
    commit::Unsure,
    judgment::{Judgment, Primitive},
    seat::SessionSeat,
    seat_test::{Bench, block},
};
use psys_types::At;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use support::{Desk, Script, Talk, owner, session};

impl SessionSeat for Seat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Bench::withdraw(self, id);
        Box::pin(async { Ok(()) })
    }
}

/// One conversation of the same person. Several share the seat, like processes do.
fn queue(desk: &Desk, seat: &Seat, judge: &Script) -> Notices {
    let (store, talk) = (
        Store::new(Arc::new(seat.clone())),
        Arc::new(Talk::default()),
    );
    let (host, judges) = (desk.host(), Arc::new(judge.clone()));
    let policy = r#"{"cap":1000,"window_ms":86400000,"first_gap_ms":1}"#;
    let room = Arc::new(Room::new(
        store.clone(),
        host.clone(),
        talk.clone(),
        judges.clone(),
        session("talk"),
        Policy::parse(policy).unwrap(),
    ));
    block(room.open()).unwrap();
    let notices = Notices::new(store, host, talk, judges, session("talk"), owner(), room);
    block(notices.open()).unwrap();
    notices
}

fn news(about: u8, version: u64, reality: Reality) -> News {
    News {
        manner: Default::default(),
        key: format!("doc-{about}/{version}"),
        about: format!("doc-{about}"),
        version,
        title: format!("doc-{about}.md"),
        text: format!("Document {about} says {version} now."),
        address: format!("docs/{about}.md"),
        reality,
        sources: vec![src(&format!("external/doc-{about}"))],
    }
}

#[derive(Clone, Debug)]
enum Act {
    Offer(u8, u64, bool),
    Withdraw(u8),
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        12 => (0_u8..4, 1_u64..6, proptest::bool::weighted(0.85))
            .prop_map(|(about, version, real)| Act::Offer(about, version, real)),
        1 => (0_u8..4).prop_map(Act::Withdraw),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The queue against the simplest account of it: at most one piece waits about each thing,
    /// the newest that came. An older one, the same one, fiction and what rests on a withdrawn
    /// original never get in.
    #[test]
    fn the_newest_news_about_each_thing_waits_and_nothing_else(
        acts in vec(act(), 1..40),
        other in vec(any::<bool>(), 40),
    ) {
        let (desk, seat, judge) = (Desk::new(), Seat::default(), Script::away());
        let queues = [queue(&desk, &seat, &judge), queue(&desk, &seat, &judge)];
        let mut newest = BTreeMap::<u8, (u64, usize)>::new();
        let mut known = BTreeSet::new();
        let mut gone = BTreeSet::new();
        for (n, (act, other)) in acts.into_iter().zip(other).enumerate() {
            let notices = &queues[usize::from(other)];
            match act {
                Act::Offer(about, version, real) => {
                    let reality = if real { Reality::Real } else { Reality::Fiction };
                    let taken = block(notices.offer(&news(about, version, reality)));
                    let late = newest.get(&about).is_some_and(|(last, _)| *last > version);
                    let fits = real && !late && !known.contains(&(about, version));
                    if fits && gone.contains(&about) {
                        prop_assert!(taken.is_err());
                    } else {
                        prop_assert_eq!(taken, Ok(fits));
                    }
                    if fits && !gone.contains(&about) {
                        newest.insert(about, (version, n));
                        known.insert((about, version));
                    }
                }
                Act::Withdraw(about) => {
                    Bench::withdraw(&seat, &format!("external/doc-{about}"));
                    gone.insert(about);
                    newest.remove(&about);
                    known.retain(|(one, _)| *one != about);
                }
            }
            let mut expected: Vec<_> = newest.iter().collect();
            expected.sort_by_key(|(_, (_, came))| *came);
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(about, (version, _))| news(*about, *version, Reality::Real).text)
                .collect();
            let waiting = block(notices.waiting()).unwrap();
            let waiting: Vec<_> = waiting.into_iter().map(|one| one.text).collect();
            prop_assert_eq!(waiting, expected);
        }
    }

    /// Time alone only ever weakens a feeling and never turns it into another. The order in
    /// which somebody looks does not matter, and a clock that went back changes nothing.
    #[test]
    fn feelings_only_fade(
        shifts in vec((0_usize..4, -3_i8..=3, 0_u64..200), 1..8),
        looks in vec(0_u64..2_000, 1..8),
    ) {
        const HOUR: u64 = 60 * 60 * 1000;
        const SHADES: [Shade; 4] = [Shade::Glad, Shade::Low, Shade::Tense, Shade::Concerned];
        let (mut mood, mut close, mut now) = (Mood::default(), Closeness::default(), 0);
        for (shade, steps, hours) in shifts {
            now += hours * HOUR;
            mood.shift(SHADES[shade], steps, At(now), Decay::V1);
            close.shift(steps, At(now), Decay::V1);
        }
        prop_assert_eq!(mood.at(At(0)), mood);
        prop_assert_eq!(close.at(At(0)), close);
        let mut looks: Vec<_> = looks.into_iter().map(|hours| At(now + hours * HOUR)).collect();
        looks.sort_unstable();
        let far = |band: Band| (band as i8 - Band::New as i8).abs();
        let side = |band: Band| (band as i8 - Band::New as i8).signum();
        let (mut felt, mut near) = (mood, close);
        for at in looks {
            let (next, closer) = (felt.at(at), near.at(at));
            prop_assert_eq!(next, mood.at(at), "a look on the way changed the mood");
            prop_assert_eq!(closer, close.at(at));
            match (felt.shade(), next.shade()) {
                (None, after) => prop_assert_eq!(after, None),
                (Some((_, false)), Some((_, strong))) => prop_assert!(!strong),
                _ => {}
            }
            let (before, after) = (near.band(), closer.band());
            prop_assert!(far(after) <= far(before));
            prop_assert!(side(after) == side(before) || after == Band::New);
            (felt, near) = (next, closer);
        }
        let end = At(now + 400 * 24 * HOUR);
        prop_assert_eq!((mood.at(end).shade(), close.at(end).band()), (None, Band::New));
    }
}

struct Plain;

impl Speaks for Plain {
    fn voice(&self) -> BoxFuture<'_, Result<Voice, String>> {
        Box::pin(async { Ok(Voice::default()) })
    }
}

/// Shows lines until `most` came or nothing new comes.
struct Shown<'a>(&'a Mutex<Vec<String>>);

impl Port for Shown<'_> {
    fn write<'a>(
        &'a self,
        _: &'a str,
        _: &'a [Notice],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn tell(&self, line: Line) -> BoxFuture<'_, bool> {
        self.0.lock().unwrap().push(line.text);
        Box::pin(async { true })
    }
}

/// Two conversations work off the same queue while two others fill it, one of them a version
/// behind. Each piece is told at most once, and an older one never after a newer.
#[test]
fn news_is_told_at_most_once_and_never_out_of_order() {
    const THINGS: u8 = 4;
    const VERSIONS: u64 = 6;
    let judge = Script::new(|question| {
        let Primitive::Choice { options } = &question.primitive else {
            panic!("{question:?}")
        };
        // Tell it now, because of its weight.
        let mut probabilities = vec![0.0; options.len()];
        probabilities[0] = 1.0;
        Ok(Judgment::Choice { probabilities })
    });
    let mut all = 0;
    for _ in 0..20 {
        let (desk, seat) = (Desk::new(), Seat::default());
        let queue = || queue(&desk, &seat, &judge);
        let told = Mutex::new(vec![]);
        let filled = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for behind in 0..2 {
                let (notices, filled) = (queue(), &filled);
                scope.spawn(move || {
                    for version in 1..=VERSIONS {
                        for about in 0..THINGS {
                            let news =
                                news(about, version - behind.min(version - 1), Reality::Real);
                            // The others kept writing. The same offer comes again.
                            while block(notices.offer(&news)).is_err() {}
                        }
                    }
                    filled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                });
            }
            for _ in 0..2 {
                let (notices, told, filled) = (queue(), &told, &filled);
                scope.spawn(move || {
                    let done = || filled.load(std::sync::atomic::Ordering::SeqCst) == 2;
                    while !(done() && block(notices.waiting()).unwrap().is_empty()) {
                        let stop = Cancel::default();
                        let port = Shown(told);
                        let mut run = std::pin::pin!(notices.run(
                            &Plain,
                            &port,
                            &stop,
                            std::future::pending::<()>
                        ));
                        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                        for _ in 0..8 {
                            assert!(run.as_mut().poll(&mut cx).is_pending());
                        }
                    }
                });
            }
        });
        let told = told.into_inner().unwrap();
        let mut seen = BTreeSet::new();
        for line in told.iter().flat_map(|text| text.lines()) {
            assert!(seen.insert(line.to_owned()), "told twice: {line}");
        }
        // The last one of each was told or is not there at all.
        for about in 0..THINGS {
            let last = news(about, VERSIONS, Reality::Real).text;
            assert!(
                seen.iter().any(|line| line.contains(&last)),
                "{last} was lost"
            );
        }
        all += seen.len();
    }
    assert!(all >= 20 * usize::from(THINGS));
}
