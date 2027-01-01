// SPDX-License-Identifier: AGPL-3.0-only
//! What holds for every number a provider or an older file can hand over.
use super::{tests::*, *};
use proptest::{collection::vec, num, option, prelude::*};

const MONTH: u64 = 31 * 24 * HOUR;

fn share() -> impl Strategy<Value = f64> {
    prop_oneof![
        4 => 0.0..1.2_f64,
        1 => prop::sample::select(vec![0.0, 0.979, 0.98, 1.0, 1.5, -0.5, 104.0]),
        1 => num::f64::ANY,
    ]
}

/// Reset times as they arrive: right, in another unit, long past or absurd.
fn reset() -> impl Strategy<Value = Option<u64>> {
    let ahead = || (60_000..MONTH).prop_map(|ms| clock::now() + ms);
    option::weighted(
        0.9,
        prop_oneof![
            3 => ahead(),
            1 => ahead().prop_map(|at| at / 1000),
            1 => ahead().prop_map(|at| at * 1000),
            1 => (0..MONTH).prop_map(|ms| clock::now() - ms),
            1 => prop::sample::select(vec![0, 1, 4_102_444_800_000, u64::MAX - 1, u64::MAX]),
            1 => any::<u64>(),
        ],
    )
}

fn report() -> impl Strategy<Value = Report> {
    let family = || option::of(prop::sample::select(vec!["opus", "haiku"]));
    let name = prop::sample::select(vec!["short", "weekly", "other"]);
    prop_oneof![
        3 => (name, family(), share(), reset(), any::<bool>(), any::<bool>()).prop_map(
            |(name, family, used, reset_at, weekly, payable)| Report::Headroom {
                name: name.into(),
                window: Window { family: family.map(Into::into), used, reset_at, weekly },
                payable,
            }
        ),
        1 => (family(), reset()).prop_map(|(family, reset_at)| Report::RateLimit {
            family: family.map(Into::into),
            reset_at,
        }),
    ]
}

fn stored() -> (tempfile::TempDir, Subscription) {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().into());
    (folder, settings)
}

fn slot(settings: &Subscription) -> Slot {
    Slot::new(settings, &settings.sign_ins[0])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn nothing_closes_an_account_for_longer_than_a_window(reports in vec(report(), 1..12)) {
        let (_folder, settings) = stored();
        let kept = slot(&settings);
        let loose = Slot::new(&super::tests::settings(&["a"], None, &[]), &settings.sign_ins[0]);
        for report in reports {
            loose.report(report.clone());
            kept.report(report);
        }
        let end = clock::now() + LONGEST;
        for slot in [&kept, &slot(&settings), &loose] {
            for model in [OPUS, HAIKU] {
                prop_assert!(slot.limited(model).is_none_or(|until| until <= end));
            }
            let standing = slot.standing();
            prop_assert!(standing.limits.iter().all(|(_, until)| *until <= end));
            prop_assert!(standing.used.is_none_or(|used| (0.0..=1.0).contains(&used)));
            prop_assert!(slot.renewal().is_none_or(|at| at <= end));
        }
    }

    /// NaN and infinity have no JSON form. One of them used to make the whole
    /// file unreadable, and every limit in it was forgotten.
    #[test]
    fn no_report_costs_what_was_known(reports in vec(report(), 0..8)) {
        let (_folder, settings) = stored();
        let until = clock::now() + 6 * 24 * HOUR;
        let first = slot(&settings);
        first.belongs_to("me");
        first.report(Report::RateLimit { family: None, reset_at: Some(until) });
        first.report(Report::AuthError);
        for report in reports {
            first.report(report);
            // Another process reads only the file.
            let other = slot(&settings);
            prop_assert!(other.limited(OPUS) >= Some(until));
            prop_assert!(other.standing().needs_sign_in);
            prop_assert_eq!(&*other.known(), &*first.known());
        }
    }

    #[test]
    fn a_share_that_is_no_number_changes_nothing(
        used in prop::sample::select(vec![f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY]),
        payable in any::<bool>(),
        reset_at in reset(),
    ) {
        let (_folder, settings) = stored();
        let slot = slot(&settings);
        slot.report(weekly(0.4, 100, true));
        let before = slot.known().clone();
        let window = Window { used, reset_at, ..Window::default() };
        slot.report(Report::Headroom { name: "weekly".into(), window, payable });
        prop_assert_eq!(&*slot.known(), &before);
    }

    /// Seconds where milliseconds belong and the reverse mean the same time.
    #[test]
    fn a_reset_in_another_unit_is_the_same_reset(ahead in 60_u64..MONTH / 1000) {
        let at = (clock::now() / 1000 + ahead) * 1000;
        for reported in [at, at / 1000, at * 1000] {
            let slot = Slot::new(&settings(&["a"], None, &[]), &settings(&["a"], None, &[]).sign_ins[0]);
            slot.report(Report::RateLimit { family: None, reset_at: Some(reported) });
            prop_assert_eq!(slot.limited(OPUS), Some(at));
        }
    }

    /// Only a cutoff of the owner closes an account on a reading, and only one
    /// that could pay.
    #[test]
    fn the_cutoff_decides_alone(
        used in 0.0..1.3_f64,
        percent in option::of(num::f64::ANY),
        payable in any::<bool>(),
        reset_at in reset(),
    ) {
        let mut settings = settings(&["a"], None, &[]);
        let chosen = percent.and_then(Cutoff::percent);
        prop_assert_eq!(
            chosen.is_some(),
            percent.is_some_and(|percent| (1.0..=100.0).contains(&percent))
        );
        settings.cutoff = chosen;
        let slot = slot(&settings);
        let window = Window { used, reset_at, ..Window::default() };
        slot.report(Report::Headroom { name: "short".into(), window, payable });
        let line = chosen.and(percent).map(|percent| percent / 100.0);
        let stops = payable && line.is_some_and(|line| used >= line);
        prop_assert_eq!(slot.limited(OPUS).is_some(), stops);
    }

    /// Two windows can close one account, and it opens with the later one.
    #[test]
    fn limits_only_grow_until_they_end(hours in vec(1_u64..700, 1..8)) {
        let (_folder, settings) = stored();
        let slots = [slot(&settings), slot(&settings)];
        let now = clock::now();
        for (at, hours) in hours.iter().enumerate() {
            let reset_at = Some(now + hours * HOUR);
            slots[at % 2].report(Report::RateLimit { family: None, reset_at });
        }
        let last = hours.iter().max().map(|hours| now + hours * HOUR);
        prop_assert!(slots.iter().all(|slot| slot.limited(HAIKU) == last));
    }

    /// Whatever was read, an account without a limit is asked.
    #[test]
    fn an_open_account_is_always_found(readings in vec((share(), any::<bool>()), 1..4)) {
        let names = &["a", "b", "c"][..readings.len()];
        let slots = Slots::open(&settings(names, None, &[])).unwrap();
        for (slot, (used, weekly)) in slots.iter().zip(readings) {
            let window = Window { used, weekly, ..Window::default() };
            slot.report(Report::Headroom { name: "short".into(), window, payable: false });
            // The shortest window has passed since, and nobody measured again.
            slot.known.lock().unwrap().limits.clear();
        }
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let answer = runtime.block_on(serve(&slots, OPUS, &Provided::default()));
        prop_assert!(answer.is_ok(), "{answer:?}");
    }

    /// Files from before these rules heal by themselves.
    #[test]
    fn an_old_file_neither_locks_an_account_nor_loses_its_limits(
        broken in share().prop_map(|used| serde_json::to_string(&used).unwrap()),
        poisoned in prop::sample::select(vec![u64::MAX, 4_102_444_800_000, 1_798_447_966_000_000]),
        read_at in prop_oneof![Just(clock::now()), any::<u64>()],
    ) {
        let (_folder, settings) = stored();
        let until = clock::now() + 24 * HOUR;
        let text = format!(
            r#"{{"limits":{{"opus":{until},"haiku":{poisoned}}},"read_at":{read_at},"revision":{REVISION},
            "payable":["short","weekly"],"windows":{{
            "short":{{"family":null,"used":{broken},"reset_at":{poisoned},"weekly":false}},
            "weekly":{{"family":null,"used":0.5,"reset_at":{until},"weekly":true}}}}}}"#
        );
        let slot = slot(&settings);
        std::fs::write(slot.file.as_ref().unwrap(), text).unwrap();
        prop_assert!(slot.limited(OPUS) >= Some(until));
        // The time that made no sense still closes the account, but only for a
        // while after it was saved, however often the file is read.
        prop_assert!(slot.limited(HAIKU).is_some_and(|at| at <= clock::now() + WINDOW));
        prop_assert!(slot.known().windows.contains_key("weekly"));
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_millis(WINDOW + HOUR);
        let file = File::options().write(true).open(slot.file.as_ref().unwrap()).unwrap();
        file.set_modified(earlier).unwrap();
        prop_assert_eq!(slot.limited(HAIKU), None);
        prop_assert!(slot.limited(OPUS) >= Some(until));
    }
}
