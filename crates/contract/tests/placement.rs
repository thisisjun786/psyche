// SPDX-License-Identifier: AGPL-3.0-only
//! Jobs reach a worker that can run them, or wait with a reason.
use psys_contract::placement::*;
use std::collections::BTreeSet;

const GB: u64 = 1 << 30;

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).into()).collect()
}

fn node(os: &str, memory: u64, slots: u32) -> NodeReport {
    NodeReport {
        capabilities: NodeCapabilities {
            os: os.into(),
            arch: "x86_64".into(),
            cpu_cores: 8,
            memory_total: memory * GB,
            max_slots: slots,
            ..Default::default()
        },
        pressure: NodePressure {
            memory_total: memory * GB,
            memory_available: memory * GB,
            disk_total: 100 * GB,
            disk_available: 90 * GB,
            max_slots: slots,
            ..Default::default()
        },
        jobs: BTreeSet::new(),
    }
}

fn gpu(mut node: NodeReport, memory: u64) -> NodeReport {
    node.capabilities.gpus.push(Gpu {
        name: "RTX".into(),
        memory: memory * GB,
        labels: set(&["cuda"]),
    });
    node
}

fn needs(change: impl FnOnce(&mut Requirements)) -> Requirements {
    let mut needs = Requirements::default();
    change(&mut needs);
    needs
}

fn on(id: &str) -> Placed {
    Placed::On(id.into())
}

fn why(placed: Placed) -> Unplaced {
    match placed {
        Placed::Waiting(why) => why,
        Placed::On(node) => panic!("placed on {node}"),
    }
}

fn harbor() -> Roster {
    let mut roster = Roster::default();
    let mut mac = node("macos", 32, 2);
    mac.capabilities.arch = "aarch64".into();
    mac.capabilities.tags = set(&["xcode"]);
    roster.report("mac", mac);
    roster.report("plain", node("linux", 32, 2));
    roster.report("render", gpu(node("linux", 64, 2), 24));
    roster
}

#[test]
fn a_job_runs_only_where_everything_it_needs_exists() {
    let mut roster = harbor();
    let cuda = |memory| {
        let labels = set(&["cuda"]);
        needs(|n| {
            n.gpu = Some(GpuNeed {
                memory: memory * GB,
                labels,
            });
        })
    };
    assert_eq!(roster.offer("train", cuda(16)), on("render"));
    let ios = needs(|n| {
        n.os = Some("macos".into());
        n.tags = set(&["xcode"]);
    });
    assert_eq!(roster.offer("ios", ios), on("mac"));
    assert_eq!(
        roster.offer("big", needs(|n| n.memory = 48 * GB)),
        on("render")
    );

    let none = why(roster.offer("huge", cuda(80)));
    assert!(none.impossible());
    assert_eq!(none.unfit.len(), 3);
    let text = none.to_string();
    assert!(
        text.contains("render: needs a GPU with 85899345920 bytes of memory and cuda"),
        "{text}"
    );

    let mixed = needs(|n| {
        n.os = Some("windows".into());
        n.arch = Some("riscv64".into());
        n.cpu_cores = 99;
        n.memory = 999 * GB;
        n.gpu = Some(GpuNeed::default());
        n.tags = set(&["dongle"]);
        n.affinity = Some(Affinity::Only("elsewhere".into()));
    });
    let missing = why(roster.offer("mixed", mixed));
    assert_eq!(
        missing.unfit["plain"].len(),
        7,
        "every reason, not the first"
    );
}

#[test]
fn a_job_with_no_worker_waits_for_one_and_says_so() {
    let mut roster = Roster::default();
    let none = why(roster.offer("first", Requirements::default()));
    assert_eq!(none.to_string(), "no worker is attached");
    roster.report("late", node("linux", 8, 1));
    let started = roster.start_waiting();
    assert_eq!((&*started[0].job, &*started[0].node), ("first", "late"));
    assert!(roster.waiting().is_empty());
}

#[test]
fn equal_workers_are_chosen_the_same_way_every_time() {
    for order in [["b", "a", "c"], ["c", "b", "a"], ["a", "c", "b"]] {
        let mut roster = Roster::default();
        for id in order {
            roster.report(id, node("linux", 16, 2));
        }
        let got: Vec<_> = (0..4)
            .map(|n| roster.offer(&format!("job{n}"), Requirements::default()))
            .collect();
        assert_eq!(got, [on("a"), on("b"), on("c"), on("a")]);
    }
}

#[test]
fn ordinary_work_leaves_the_graphics_card_free_and_affinity_wins() {
    let mut roster = harbor();
    roster.remove("mac").unwrap();
    assert_eq!(roster.offer("one", Requirements::default()), on("plain"));
    let prefer = |id: &str| needs(|n| n.affinity = Some(Affinity::Prefer(id.into())));
    assert_eq!(roster.offer("two", prefer("render")), on("render"));
    assert_eq!(roster.offer("three", prefer("render")), on("render"));
    // The preferred worker is full, so another one will do.
    assert_eq!(roster.offer("four", prefer("render")), on("plain"));
    let only = needs(|n| n.affinity = Some(Affinity::Only("render".into())));
    let full = why(roster.offer("five", only));
    assert!(!full.impossible());
    assert_eq!(
        full.busy["render"],
        Unready::Overloaded([Overload::Slots].into())
    );
}

#[test]
fn placements_between_two_reports_never_promise_the_same_room_twice() {
    let mut roster = Roster::default();
    roster.report("one", node("linux", 16, 8));
    let job = || needs(|n| n.memory = 10 * GB);
    assert_eq!(roster.offer("a", job()), on("one"));
    let second = why(roster.offer("b", job()));
    assert_eq!(
        second.busy["one"],
        Unready::Memory {
            need: 10 * GB,
            free: 6 * GB
        }
    );
    // Now the job is in the worker's own numbers and is not counted again.
    let mut now = node("linux", 16, 8);
    now.pressure.memory_available = 10 * GB;
    now.pressure.active_slots = 1;
    now.jobs = set(&["a"]);
    roster.report("one", now);
    assert_eq!(roster.start_waiting()[0].job, "b");
}

#[test]
fn an_overloaded_worker_sheds_new_work_and_nothing_is_lost() {
    let mut roster = Roster::default();
    let busy = |percent| {
        let mut report = node("linux", 16, 8);
        report.pressure.cpu_percent = percent;
        report
    };
    roster.report("a", busy(0));
    assert_eq!(roster.offer("kept", Requirements::default()), on("a"));
    roster.report("a", busy(300));
    roster.report("b", node("linux", 16, 1));
    assert_eq!(roster.offer("moved", Requirements::default()), on("b"));
    let held = why(roster.offer("queued", Requirements::default()));
    assert_eq!(held.busy["a"], Unready::Overloaded([Overload::Cpu].into()));
    assert_eq!(roster.holder("kept"), Some("a"), "started work stays");

    // Below the limit but above the point of return: still closed.
    for percent in [240, 200, 151, 249] {
        roster.report("a", busy(percent));
        assert_eq!(roster.start_waiting(), []);
    }
    roster.report("a", busy(150));
    assert_eq!(roster.start_waiting()[0].node, "a");
    // And it stays open until the upper limit.
    roster.report("a", busy(249));
    assert_eq!(roster.offer("next", Requirements::default()), on("a"));
}

#[test]
fn a_worker_that_turns_a_job_down_hands_it_on_until_its_next_report() {
    let mut roster = Roster::default();
    roster.report("a", node("linux", 16, 2));
    assert_eq!(roster.offer("job", Requirements::default()), on("a"));
    let low = BTreeSet::from([Overload::Memory]);
    assert_eq!(roster.refused("job", "b", low.clone()), None);
    let waits = roster.refused("job", "a", low.clone()).map(why).unwrap();
    assert_eq!(waits.busy["a"], Unready::Refused(low.clone()));
    roster.offer("later", Requirements::default());
    roster.report("b", node("linux", 16, 1));
    let started = roster.start_waiting();
    assert_eq!((&*started[0].job, &*started[0].node), ("job", "b"));
    assert_eq!(started.len(), 1, "a has not reported again");
    roster.report("a", node("linux", 16, 2));
    assert_eq!(roster.start_waiting()[0].job, "later");
}

#[test]
fn a_lost_worker_keeps_its_jobs_until_the_core_takes_them_back() {
    let mut roster = Roster::default();
    roster.report("a", node("linux", 16, 2));
    roster.report("b", node("linux", 16, 2));
    roster.offer(
        "job",
        needs(|n| n.affinity = Some(Affinity::Prefer("a".into()))),
    );
    assert_eq!(roster.remove("a").unwrap(), ["job"]);
    assert_eq!(roster.remove("a"), Err(NoSuchNode));
    assert_eq!(roster.start_waiting(), [], "it may still be running there");
    assert_eq!(roster.offer("job", Requirements::default()), on("a"));
    assert_eq!(roster.requeue("job"), Some(on("b")));
    assert!(roster.ended("job"));
    assert!(!roster.ended("job"));
}

#[test]
fn a_draining_worker_finishes_and_takes_nothing() {
    let mut admission = Admission::default();
    let mut now = node("linux", 16, 2).pressure;
    admission.observe(&now);
    assert_eq!(admission.admit(), Ok(()));
    now.draining = true;
    admission.observe(&now);
    assert_eq!(admission.admit(), Err([Overload::Draining].into()));
    now.draining = false;
    admission.observe(&now);
    assert_eq!(admission.admit(), Ok(()));
}

#[test]
fn memory_and_disk_have_to_recover_and_a_free_slot_does_not() {
    let mut admission = Admission::default();
    let mut now = node("linux", 100, 1).pressure;
    let mut after = |change: &dyn Fn(&mut NodePressure)| {
        change(&mut now);
        admission.observe(&now);
        admission.admit().err().unwrap_or_default()
    };
    assert_eq!(
        after(&|p| p.memory_available = 8 * GB),
        [Overload::Memory].into()
    );
    assert_eq!(
        after(&|p| p.memory_available = 15 * GB),
        [Overload::Memory].into()
    );
    assert_eq!(after(&|p| p.memory_available = 16 * GB), [].into());
    assert_eq!(
        after(&|p| p.disk_available = 5 * GB),
        [Overload::Disk].into()
    );
    assert_eq!(
        after(&|p| p.disk_available = 9 * GB),
        [Overload::Disk].into()
    );
    assert_eq!(after(&|p| p.disk_available = 10 * GB), [].into());
    assert_eq!(after(&|p| p.active_slots = 1), [Overload::Slots].into());
    assert_eq!(after(&|p| p.active_slots = 0), [].into());
}

#[test]
fn watermarks_without_a_gap_are_refused() {
    let change = |f: &dyn Fn(&mut Watermarks)| {
        let mut marks = Watermarks::default();
        f(&mut marks);
        Admission::new(marks).err().map(|e| e.0)
    };
    assert_eq!(change(&|_| {}), None);
    assert_eq!(change(&|m| m.cpu.resume = m.cpu.stop), Some("CPU"));
    assert_eq!(
        change(&|m| m.free_memory.resume = m.free_memory.stop),
        Some("free memory")
    );
    assert_eq!(change(&|m| m.free_disk.resume = 101), Some("free disk"));
}

#[test]
fn a_finished_job_frees_its_slot_before_the_next_report() {
    let mut roster = Roster::default();
    let mut full = node("linux", 16, 1);
    full.pressure.active_slots = 1;
    full.jobs = set(&["old"]);
    roster.report("a", node("linux", 16, 1));
    roster.offer("old", Requirements::default());
    roster.report("a", full);
    roster.offer("new", Requirements::default());
    assert_eq!(roster.start_waiting(), []);
    assert!(roster.ended("old"));
    assert_eq!(roster.start_waiting()[0].job, "new");
}

#[test]
fn a_report_from_a_newer_worker_still_reads() {
    let mut text = serde_json::to_value(node("linux", 16, 1)).unwrap();
    text["battery"] = 80.into();
    text["pressure"]["temperature"] = 60.into();
    let read: NodeReport = serde_json::from_value(text).unwrap();
    assert_eq!(read, node("linux", 16, 1));
}
