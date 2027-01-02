// SPDX-License-Identifier: AGPL-3.0-only
//! A slot wakes the product once, whatever happens to the hub and its clocks.
use psys_backend::{
    Error,
    clock::{Clock, Misfire, Plan, Standing, When, Woken},
    store::{FileStore, Store},
};
use psys_types::At;
use std::{path::Path, sync::Arc};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// 2027-03-13T00:00:00Z, the day before New York skips an hour.
const START: u64 = 1_804_896_000_000;

fn open(dir: &Path) -> FileStore {
    FileStore::open(dir).unwrap()
}

fn every(every_ms: u64) -> When {
    When::Every {
        every_ms,
        from_ms: START,
    }
}

fn daily(expression: &str, zone: &str) -> When {
    When::Cron {
        expression: expression.into(),
        zone: zone.into(),
    }
}

fn slots(woken: &Woken) -> Vec<u64> {
    woken.fires.iter().map(|fire| fire.scheduled_ms).collect()
}

#[tokio::test]
async fn cron_interval_and_single_times_fire_on_their_slot() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let now = At(START + 1);
    let at = |ms| When::Once { at_ms: ms };
    let plan = |when| Plan::new(when, Misfire::Skip);
    let cron = daily("0 9 * * *", "Asia/Seoul");
    clock.put("report", plan(cron), At(START)).await.unwrap();
    clock.put("pulse", plan(every(HOUR)), now).await.unwrap();
    let once = plan(at(START + 90 * MINUTE));
    clock.put("call", once, now).await.unwrap();

    // 09:00 in Seoul is midnight UTC, the moment this schedule was made.
    let first = clock.poll(now).await.unwrap();
    assert_eq!(slots(&first), [START]);
    assert_eq!(first.fires[0].id, format!("report@{START}"));
    assert_eq!(first.fires[0].fired_ms, now.0);

    assert_eq!(clock.next_wake().await.unwrap(), Some(At(START + HOUR)));
    assert!(slots(&clock.poll(At(START + HOUR - 1)).await.unwrap()).is_empty());
    let later = clock.poll(At(START + HOUR)).await.unwrap();
    assert_eq!(slots(&later), [START + HOUR]);
    let call = clock.poll(At(START + 90 * MINUTE)).await.unwrap();
    assert_eq!(call.fires[0].schedule, "call");
    let ended = clock.schedules().await.unwrap();
    let call = ended.iter().find(|s| s.id == "call").unwrap();
    assert_eq!(call.standing, Standing::Ended);
}

#[tokio::test]
async fn restarts_never_repeat_a_slot_and_never_lose_its_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let plan = Plan::new(every(HOUR), Misfire::CoalesceOne);
    let mut fired = Vec::new();
    for hour in 1..=5 {
        // The hub restarts before every poll and declares its schedule again.
        let store = open(dir.path());
        let clock = Clock::new(&store);
        clock
            .put("pulse", plan.clone(), At(START + 1))
            .await
            .unwrap();
        let now = At(START + hour * HOUR + 5);
        fired.extend(slots(&clock.poll(now).await.unwrap()));
        assert!(slots(&clock.poll(now).await.unwrap()).is_empty());
        // Also not if the computer's clock goes back.
        let back = At(START + hour * HOUR - 10);
        assert!(slots(&clock.poll(back).await.unwrap()).is_empty());
    }
    assert_eq!(fired, (1..=5).map(|h| START + h * HOUR).collect::<Vec<_>>());

    // The product crashed before it finished any of them.
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let open = clock.unfinished().await.unwrap();
    assert_eq!(open.len(), 5);
    for _ in 0..2 {
        clock.finish(&open[0].id).await.unwrap();
    }
    assert_eq!(clock.unfinished().await.unwrap(), open[1..]);
}

#[tokio::test(flavor = "multi_thread")]
async fn hubs_that_poll_together_share_the_slots() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(open(dir.path()));
    let plan = Plan::new(every(HOUR), Misfire::CoalesceOne);
    let clock = Clock::new(store.as_ref());
    for id in ["a", "b", "c"] {
        clock.put(id, plan.clone(), At(START + 1)).await.unwrap();
    }
    let polls: Vec<_> = (0..8)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move { Clock::new(store.as_ref()).poll(At(START + HOUR)).await })
        })
        .collect();
    let mut ids = Vec::new();
    for poll in polls {
        ids.extend(poll.await.unwrap().unwrap().fires.into_iter().map(|f| f.id));
    }
    ids.sort();
    let slot = START + HOUR;
    let wanted: Vec<_> = ["a", "b", "c"].map(|id| format!("{id}@{slot}")).into();
    assert_eq!(ids, wanted);
}

#[tokio::test]
async fn each_misfire_rule_treats_a_night_of_sleep_its_own_way() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let rules = [
        ("skip", Misfire::Skip),
        ("one", Misfire::CoalesceOne),
        ("all", Misfire::CatchUp { most: 3 }),
    ];
    for (id, rule) in rules {
        let plan = Plan::new(every(HOUR), rule);
        clock.put(id, plan, At(START + 1)).await.unwrap();
    }
    // Asleep from 00:00 to 08:30. Eight slots passed.
    let woken = clock.poll(At(START + 8 * HOUR + HOUR / 2)).await.unwrap();
    let of = |id: &str| -> Vec<_> {
        let fires = woken.fires.iter().filter(|fire| fire.schedule == id);
        fires
            .map(|f| ((f.scheduled_ms - START) / HOUR, f.coalesced))
            .collect()
    };
    assert_eq!(of("skip"), []);
    assert_eq!(of("one"), [(8, 7)]);
    assert_eq!(of("all"), [(6, 0), (7, 0), (8, 0)]);
    let left_out: Vec<_> = woken
        .skipped
        .iter()
        .map(|s| (s.schedule.as_str(), s.count))
        .collect();
    assert_eq!(left_out, [("all", 5), ("skip", 8)]);
    // The record stays with the schedule.
    let saved = clock.schedules().await.unwrap();
    let skip = saved.iter().find(|s| s.id == "skip").unwrap();
    assert_eq!(skip.skipped.as_ref().unwrap().count, 8);
    // All three go on with the ninth.
    let next = clock.poll(At(START + 9 * HOUR + 1)).await.unwrap();
    assert_eq!(slots(&next), [START + 9 * HOUR; 3]);
}

#[tokio::test]
async fn daylight_saving_gives_one_wake_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let plan = Plan::new(daily("30 2 * * *", "America/New_York"), Misfire::Skip);
    clock.put("night", plan, At(START)).await.unwrap();
    // New York skips 02:30 on 14 March 2027 and repeats 01:00 to 02:00 on 7 November.
    let mut fired = Vec::new();
    let mut now = START;
    while now < START + 250 * DAY {
        fired.extend(slots(&clock.poll(At(now)).await.unwrap()));
        now = clock.next_wake().await.unwrap().unwrap().0;
    }
    assert!((249..=250).contains(&fired.len()), "{}", fired.len());
    let gaps: Vec<_> = fired
        .windows(2)
        .map(|pair| (pair[1] - pair[0]) / HOUR)
        .collect();
    // The shifted slot is an hour late, and November's day has 25 hours.
    assert_eq!(gaps[..3], [24, 23, 24]);
    assert_eq!(gaps.iter().filter(|gap| **gap == 25).count(), 1);
    assert!(gaps.iter().all(|gap| (23..=25).contains(gap)));
}

#[tokio::test]
async fn moving_to_another_time_zone_repeats_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let plan = |zone| Plan::new(daily("0 9 * * *", zone), Misfire::Skip);
    clock
        .put("report", plan("Asia/Seoul"), At(START))
        .await
        .unwrap();
    assert_eq!(slots(&clock.poll(At(START)).await.unwrap()), [START]);
    // The same slot under another name, in the same minute.
    clock
        .put("report", plan("Asia/Tokyo"), At(START))
        .await
        .unwrap();
    assert!(slots(&clock.poll(At(START)).await.unwrap()).is_empty());
    let moved = clock
        .put("report", plan("Europe/Paris"), At(START))
        .await
        .unwrap();
    assert_eq!(moved.next_ms, Some(START + 8 * HOUR));
}

#[tokio::test]
async fn pause_resume_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let hourly = Plan::new(every(HOUR), Misfire::CoalesceOne);
    let once = |ms| Plan::new(When::Once { at_ms: ms }, Misfire::CoalesceOne);
    clock
        .put("pulse", hourly.clone(), At(START + 1))
        .await
        .unwrap();
    clock
        .put("call", once(START + HOUR), At(START))
        .await
        .unwrap();
    for id in ["pulse", "call"] {
        clock.pause(id).await.unwrap();
        // Declared again at a restart, it stays paused.
    }
    let same = clock
        .put("pulse", hourly.clone(), At(START + 1))
        .await
        .unwrap();
    assert_eq!(same.standing, Standing::Paused);
    let later = At(START + 3 * HOUR + 1);
    assert_eq!(clock.poll(later).await.unwrap(), Woken::default());
    assert_eq!(clock.next_wake().await.unwrap(), None);

    for id in ["pulse", "call"] {
        clock.resume(id, later).await.unwrap();
    }
    // The single time was due during the pause and is not lost.
    let woken = clock.poll(later).await.unwrap();
    assert_eq!(woken.fires.len(), 1);
    assert_eq!(woken.fires[0].schedule, "call");
    assert_eq!(clock.next_wake().await.unwrap(), Some(At(START + 4 * HOUR)));

    clock.cancel("pulse").await.unwrap();
    clock.cancel("pulse").await.unwrap();
    assert_eq!(
        clock.poll(At(START + 9 * HOUR)).await.unwrap(),
        Woken::default()
    );
    let revived = clock.put("pulse", hourly, later).await;
    assert_eq!(revived, Err(Error::Cancelled));
    assert_eq!(clock.pause("nothing").await, Err(Error::NoSuch));
}

#[tokio::test]
async fn jitter_spreads_schedules_and_keeps_each_even() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let plan = Plan {
        jitter_ms: 10 * MINUTE,
        ..Plan::new(every(HOUR), Misfire::Skip)
    };
    for n in 0..20 {
        let id = format!("job-{n}");
        clock.put(&id, plan.clone(), At(START + 1)).await.unwrap();
    }
    let mut wakes = Vec::new();
    while wakes.len() < 40 {
        let now = clock.next_wake().await.unwrap().unwrap();
        for fire in clock.poll(now).await.unwrap().fires {
            assert!(fire.fired_ms - fire.scheduled_ms <= 10 * MINUTE);
            wakes.push((fire.schedule, fire.fired_ms));
        }
    }
    let (first, second) = wakes.split_at(20);
    let moments: std::collections::BTreeSet<_> = first.iter().map(|(_, at)| at).collect();
    assert!(moments.len() > 10, "all at once: {moments:?}");
    for (id, at) in first {
        assert!(second.contains(&(id.clone(), at + HOUR)));
    }
}

#[tokio::test]
async fn plans_that_cannot_work_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    for when in [
        every(0),
        daily("0 0 31 2 *", "UTC"),
        daily("0 0 * * *", "Nowhere"),
        When::Once { at_ms: u64::MAX },
    ] {
        let put = clock
            .put("x", Plan::new(when, Misfire::Skip), At(START))
            .await;
        assert!(matches!(put, Err(Error::Invalid(_))), "{put:?}");
    }
    let none = Plan::new(every(HOUR), Misfire::CatchUp { most: 0 });
    assert!(clock.put("x", none, At(START)).await.is_err());
    let blank = clock.put(" ", Plan::new(every(HOUR), Misfire::Skip), At(START));
    assert!(blank.await.is_err());
    assert_eq!(clock.schedules().await.unwrap(), []);
}

/// What a day of sleep leaves, and the same after a change of plan right at the end.
#[tokio::test]
async fn a_new_plan_first_deals_with_what_the_old_one_missed() {
    let now = At(START + DAY + MINUTE / 2);
    let new = Plan::new(daily("30 12 * * *", "UTC"), Misfire::Skip);
    let midday = START + DAY + 12 * HOUR + 30 * MINUTE;
    for when in [every(6 * HOUR), daily("0 0,6,12,18 * * *", "UTC")] {
        for misfire in [
            Misfire::CoalesceOne,
            Misfire::Skip,
            Misfire::CatchUp { most: 2 },
        ] {
            let plan = Plan::new(when.clone(), misfire);
            let dir = tempfile::tempdir().unwrap();
            let store = open(dir.path());
            let clock = Clock::new(&store);
            clock.put("same", plan.clone(), At(START)).await.unwrap();
            clock.put("new", plan.clone(), At(START)).await.unwrap();
            clock.put("new", new.clone(), now).await.unwrap();
            // Another program declares its plan, and the first one stops.
            clock.put("new", new.clone(), now).await.unwrap();
            drop(store);

            let store = open(dir.path());
            let clock = Clock::new(&store);
            assert!(clock.next_wake().await.unwrap().unwrap() <= now);
            let later = At(now.0 + 5);
            let woken = clock.poll(later).await.unwrap();
            let of = |id: &str| {
                let fires = woken.fires.iter().filter(|fire| fire.schedule == id);
                let fires: Vec<_> = fires
                    .map(|fire| (fire.scheduled_ms, fire.fired_ms, fire.coalesced))
                    .collect();
                let skipped = woken.skipped.iter().filter(|left| left.schedule == id);
                (fires, skipped.map(|left| left.count).sum::<u64>())
            };
            assert_eq!(of("new"), of("same"), "{plan:?}");
            let (fires, skipped) = of("new");
            let all = fires.len() as u64 + skipped + fires.iter().map(|fire| fire.2).sum::<u64>();
            assert_eq!(all, 5, "{plan:?}");
            assert_eq!(clock.unfinished().await.unwrap().len(), woken.fires.len());

            // It is over, and the new plan goes on from there.
            assert_eq!(clock.poll(later).await.unwrap(), Woken::default());
            clock.cancel("same").await.unwrap();
            assert_eq!(clock.next_wake().await.unwrap(), Some(At(midday)));
            assert_eq!(slots(&clock.poll(At(midday)).await.unwrap()), [midday]);
        }
    }
}

#[tokio::test]
async fn a_new_plan_wakes_nothing_before_the_jitter_of_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let old = Plan {
        jitter_ms: 50 * MINUTE,
        ..Plan::new(every(HOUR), Misfire::CatchUp { most: 5 })
    };
    clock.put("same", old.clone(), At(START)).await.unwrap();
    let first = clock.next_wake().await.unwrap().unwrap().0;
    clock.poll(At(first)).await.unwrap();
    let due = clock.next_wake().await.unwrap().unwrap().0;
    let slot = due - due % HOUR;
    assert!(due > slot + 1, "this ID has a delay");

    clock.cancel("same").await.unwrap();
    // The ID decides the delay, so another store starts over with the same one.
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    clock.put("same", old, At(START)).await.unwrap();
    clock.poll(At(first)).await.unwrap();
    let new = Plan::new(every(DAY), Misfire::Skip);
    clock.put("same", new, At(slot + 1)).await.unwrap();
    assert_eq!(clock.next_wake().await.unwrap(), Some(At(due)));
    let early = clock.poll(At(due - 1)).await.unwrap();
    assert_eq!(early, Woken::default());
    assert_eq!(slots(&clock.poll(At(due)).await.unwrap()), [slot]);
    assert_eq!(clock.poll(At(due)).await.unwrap(), Woken::default());
}

#[tokio::test]
async fn each_slot_that_jitter_holds_back_keeps_its_own_time_under_a_new_plan() {
    let misfires = [
        Misfire::Skip,
        Misfire::CoalesceOne,
        Misfire::CatchUp { most: 2 },
    ];
    for misfire in misfires {
        // The delay is longer than the interval and than the grace of a minute.
        let old = Plan {
            jitter_ms: 6 * HOUR,
            ..Plan::new(every(10 * MINUTE), misfire)
        };
        let mut wakes = Vec::new();
        for replaced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = open(dir.path());
            let clock = Clock::new(&store);
            clock.put("same", old.clone(), At(START)).await.unwrap();
            let due = clock.next_wake().await.unwrap().unwrap().0;
            let now = At(due - 5 * MINUTE);
            assert!(now.0 > START + HOUR, "this ID has a long delay");
            if replaced {
                let new = Plan::new(every(DAY), Misfire::Skip);
                clock.put("same", new, now).await.unwrap();
            }
            let mut own = Vec::new();
            while let Some(next) = clock.next_wake().await.unwrap() {
                let woken = clock.poll(next).await.unwrap();
                assert_eq!(woken.skipped, []);
                let mut fires = woken.fires.into_iter();
                let Some(fire) = fires.find(|fire| fire.scheduled_ms <= now.0) else {
                    break;
                };
                own.push((fire.scheduled_ms, fire.fired_ms));
            }
            assert!(own.len() > 6);
            wakes.push(own);
        }
        assert_eq!(wakes[0], wakes[1], "{misfire:?}");
    }
}

#[tokio::test]
async fn what_a_new_plan_owes_waits_for_a_pause_and_ends_with_a_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let clock = Clock::new(&store);
    let now = At(START + DAY);
    let old = Plan::new(every(HOUR), Misfire::CoalesceOne);
    // The new plan has no slot left, and what the old one missed still comes.
    let over = Plan::new(When::Once { at_ms: START }, Misfire::Skip);
    for id in ["paused", "cancelled", "over"] {
        clock.put(id, old.clone(), At(START)).await.unwrap();
        clock.put(id, over.clone(), now).await.unwrap();
    }
    clock.cancel("cancelled").await.unwrap();
    clock.pause("paused").await.unwrap();
    let ended = clock.poll(now).await.unwrap();
    let ids: Vec<_> = ended.fires.iter().map(|fire| &*fire.id).collect();
    let last = format!("@{}", now.0);
    assert_eq!(ids, [format!("over{last}")]);
    assert_eq!(clock.next_wake().await.unwrap(), None);
    clock.resume("paused", now).await.unwrap();
    let resumed = clock.poll(now).await.unwrap();
    assert_eq!(resumed.fires[0].id, format!("paused{last}"));

    // A single time that changes is moved, and wakes only then.
    let at = |at_ms| Plan::new(When::Once { at_ms }, Misfire::CoalesceOne);
    clock
        .put("call", at(START + HOUR), At(START))
        .await
        .unwrap();
    clock.put("call", at(now.0 + HOUR), now).await.unwrap();
    assert_eq!(clock.poll(now).await.unwrap(), Woken::default());
    let moved = clock.poll(At(now.0 + HOUR)).await.unwrap();
    assert_eq!(slots(&moved), [now.0 + HOUR]);

    // Nothing wakes during a pause.
    clock.put("rest", old.clone(), At(START)).await.unwrap();
    clock
        .put("rest", Plan::new(every(DAY), Misfire::Skip), now)
        .await
        .unwrap();
    clock.pause("rest").await.unwrap();
    assert_eq!(clock.next_wake().await.unwrap(), None);
    assert_eq!(clock.poll(now).await.unwrap(), Woken::default());
    clock.resume("rest", now).await.unwrap();
    assert_eq!(slots(&clock.poll(now).await.unwrap()), [now.0]);
}
