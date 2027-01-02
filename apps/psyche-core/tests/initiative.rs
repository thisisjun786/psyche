// SPDX-License-Identifier: AGPL-3.0-only
use psys::initiative::*;
use psys_behavior::advice::Change;
use psys_outlets::{At, Owner, outlets::SourceRef};
use psys_runtime::host::preview::ReadGrant;
use std::{
    fs::{self, File},
    io::Seek,
    path::Path,
};

fn who(person: &str, agent: &str) -> Owner {
    Owner::new("desk", person, agent).unwrap()
}

fn contacts(cap: usize) -> Contacts {
    Contacts::new(Limits {
        cap,
        window_ms: 100.try_into().unwrap(),
        first_gap_ms: 5.try_into().unwrap(),
    })
}

fn grant<'a>(owner: &'a Owner, file: &'a File, budget: usize) -> ReadGrant<'a> {
    ReadGrant {
        owner,
        file,
        source: SourceRef {
            id: "agenda".into(),
            revision: 1,
        },
        byte_budget: budget,
    }
}

fn change() -> Change<'static> {
    Change {
        before: "Friday",
        after: "Monday",
    }
}

fn source(root: &Path) -> File {
    let path = root.join("original");
    fs::write(&path, "Meet on Friday").unwrap();
    File::open(path).unwrap()
}

#[test]
fn shared_limit_covers_both_kinds_but_promises_still_reach_the_room_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = source(dir.path());
    let mut book = contacts(2);
    let a = who("one", "a");
    let b = who("one", "b");
    let other = who("two", "a");
    let first = book.queue(&a).unwrap();
    let second = book.queue(&b).unwrap();
    let excess = book.queue(&a).unwrap();
    assert_eq!(book.check_in(first, At(0)), Some(a.clone()));
    assert!(book.propose(
        second,
        At(5),
        Some(grant(&b, &file, 128)),
        change(),
        |owner, view| {
            assert_eq!(owner, &b);
            assert_eq!(view.original, "Meet on Friday");
            assert_eq!(view.draft, "Meet on Monday");
        }
    ));
    assert_eq!(book.check_in(excess, At(80)), None);
    let pending = book.queue(&b).unwrap();
    let another = source(dir.path());
    assert!(!book.propose(
        pending,
        At(80),
        Some(grant(&b, &another, 128)),
        change(),
        |_, _| panic!()
    ));
    let pending = book.queue(&other).unwrap();
    assert_eq!(book.check_in(pending, At(80)), Some(other));

    book.preference(&a, Preference::NotificationsOff);
    assert!(book.queue(&b).is_none());
    let report = Report {
        owner: b.clone(),
        promise: "follow-up".into(),
        due: At(90),
        text: "Done".into(),
    };
    assert!(!book.post_report(&report, At(89)));
    assert!(book.post_report(&report, At(90)));
    assert!(!book.post_report(&report, At(91)));
    assert_eq!(book.reports(&a).collect::<Vec<_>>(), [&report]);
    book.preference(&b, Preference::Open);
    let next = book.queue(&b).unwrap();
    assert_eq!(book.check_in(next, At(100)), Some(b));
}

#[test]
fn simultaneous_senders_share_one_slot() {
    let mut book = contacts(1);
    let queue: Vec<_> = (0..8)
        .map(|i| book.queue(&who("one", &i.to_string())).unwrap())
        .collect();
    let book = std::sync::Mutex::new(book);
    std::thread::scope(|scope| {
        let handles: Vec<_> = queue
            .into_iter()
            .map(|ticket| scope.spawn(|| book.lock().unwrap().check_in(ticket, At(1))))
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .filter_map(|h| h.join().unwrap())
                .count(),
            1
        );
    });
}

#[test]
fn stop_invalidates_queued_work_across_resume_and_never_resets_backoff() {
    let mut book = contacts(10);
    let a = who("one", "a");
    let b = who("one", "b");
    for (now, allowed) in [(0, true), (4, false), (5, true), (10, false)] {
        let ticket = book.queue(&a).unwrap();
        assert_eq!(book.check_in(ticket, At(now)).is_some(), allowed);
    }
    let old = book.queue(&a).unwrap();
    book.preference(&b, Preference::Stopped);
    book.replied(&a);
    assert!(book.queue(&a).is_none());
    book.preference(&a, Preference::Open);
    let early = book.queue(&a).unwrap();
    assert_eq!(book.check_in(early, At(14)), None);
    assert_eq!(book.check_in(old, At(15)), None);
    let fresh = book.queue(&b).unwrap();
    assert_eq!(book.check_in(fresh, At(15)), Some(b));
    book.replied(&a);
    let fresh = book.queue(&a).unwrap();
    assert_eq!(book.check_in(fresh, At(16)), Some(a));
}

#[test]
fn no_permission_no_budget_wrong_audience_and_cancelled_work_do_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = source(dir.path());
    let mut book = contacts(1);
    let a = who("one", "a");
    let b = who("two", "a");
    for grant in [None, Some(grant(&a, &file, 0)), Some(grant(&b, &file, 128))] {
        let ticket = book.queue(&a).unwrap();
        assert!(!book.propose(ticket, At(0), grant, change(), |_, _| panic!()));
    }
    let ticket = book.queue(&a).unwrap();
    book.preference(&a, Preference::Quiet);
    book.preference(&a, Preference::Open);
    assert!(!book.propose(
        ticket,
        At(0),
        Some(grant(&a, &file, 128)),
        change(),
        |_, _| panic!()
    ));
    assert_eq!(file.stream_position().unwrap(), 0);
}

#[test]
fn preview_is_local_ephemeral_and_requires_fresh_matching_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let a = who("one", "a");
    let mut book = contacts(4);
    for (i, (before, shown)) in [("Sunday", false), ("Friday", true), ("Friday", false)]
        .into_iter()
        .enumerate()
    {
        let file = File::open(dir.path().join("original")).unwrap_or_else(|_| source(dir.path()));
        let ticket = book.queue(&a).unwrap();
        assert_eq!(
            book.propose(
                ticket,
                At(i as u64 * 10),
                Some(grant(&a, &file, 128)),
                Change { before, ..change() },
                |_, view| {
                    assert!(shown);
                    assert_eq!(view.draft, "Meet on Monday");
                    assert_eq!(view.source.revision, 1);
                }
            ),
            shown
        );
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("original")).unwrap(),
        "Meet on Friday"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(book.reports(&a).count(), 0);
}

#[test]
fn failed_later_preview_cannot_free_a_slot_after_clock_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let file = source(dir.path());
    let mut book = contacts(1);
    let owner = who("one", "a");
    let first = book.queue(&owner).unwrap();
    assert!(book.check_in(first, At(0)).is_some());
    let failed = book.queue(&owner).unwrap();
    assert!(!book.propose(
        failed,
        At(100),
        Some(grant(&owner, &file, 0)),
        change(),
        |_, _| panic!()
    ));
    let early = book.queue(&owner).unwrap();
    assert!(book.check_in(early, At(50)).is_none());
    let later = book.queue(&owner).unwrap();
    assert!(book.check_in(later, At(100)).is_some());
}

#[test]
fn only_a_direct_request_stops_contact() {
    for text in [
        "Stop checking in on me.",
        "please don\u{2019}t contact me",
        "이제 먼저 연락하지 마",
    ] {
        assert_eq!(intent(text), Intent::Stop, "{text}");
    }
    for text in [
        "Should I stop checking in?",
        "She wrote \"stop contacting me\" to the bank.",
        "Did the contact form stop working?",
        "안부 전해 줘",
    ] {
        assert_eq!(intent(text), Intent::Unclear, "{text}");
    }
    assert_eq!(intent("Thanks, the invoice is paid."), Intent::Reply);
}

#[test]
fn a_rebuilt_book_keeps_the_allowance_and_spacing() {
    let a = who("one", "a");
    let mut book = contacts(2);
    assert_eq!(book.next(&a), Some(At(0)));
    book.restore(&a, At(10), None);
    assert!(book.backing_off(&a));
    assert_eq!(book.next(&a), Some(At(15)));
    let early = book.queue(&a).unwrap();
    assert_eq!(book.check_in(early, At(14)), None);
    book.replied(&a);
    assert!(!book.backing_off(&a));
    let ticket = book.queue(&a).unwrap();
    assert_eq!(book.check_in(ticket, At(15)), Some(a.clone()));
    book.replied(&a);
    // The window decides once the cap is spent.
    assert_eq!(book.next(&a), Some(At(110)));
    book.preference(&a, Preference::Stopped);
    assert_eq!(book.next(&a), None);
}

#[test]
fn a_gap_or_window_at_the_end_of_time_waits_and_never_overflows() {
    let a = who("one", "a");
    let forever = std::num::NonZeroU64::MAX;
    let day = 100.try_into().unwrap();
    for (window_ms, first_gap_ms) in [(day, forever), (forever, day), (forever, forever)] {
        let mut book = Contacts::new(Limits {
            cap: 1,
            window_ms,
            first_gap_ms,
        });
        book.restore(&a, At(10), None);
        assert_eq!(book.next(&a), Some(At(u64::MAX)));
        // A clock set back must not open the window either.
        for now in [0, 10, 1_000, u64::MAX - 1] {
            let ticket = book.queue(&a).unwrap();
            assert_eq!(book.check_in(ticket, At(now)), None, "{now}");
        }
        // Another unanswered contact doubles the gap, which is at its end already.
        book.restore(&a, At(u64::MAX), None);
        assert_eq!(book.next(&a), Some(At(u64::MAX)));
    }
}
