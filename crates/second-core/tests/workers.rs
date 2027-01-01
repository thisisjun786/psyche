// SPDX-License-Identifier: AGPL-3.0-only
//! The harbour log spreads its work over three computers. It needs the shared
//! parts and a store, and nothing of the first core.
use psys_contract::handoff::{Notes, Parcel, ParcelLimits};
use psys_contract::outbound::OutboundPolicy;
use psys_contract::placement::{
    Admission, Affinity, BestFit, Gpu, GpuNeed, NodeReport, Overload, Placed, Requirements, Roster,
    Watermarks,
};
use psys_git_sync::checkout::Checkout;
use psys_git_sync::landing::{Branches, CheckRun, CheckState, NotLanded, Required, land};
use psys_kit::node;
use psys_kit::outbound::Outbound;
use psys_kit::slots::{Finished, Slot, Slots};
use psys_storage::large_files::LargeFiles;
use psys_storage::transport::{Contents, carry, pack, unpack};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

/// One attached computer. Only its size is made up.
struct Quay {
    slots: Slots,
    store: LargeFiles,
    admission: Admission,
    report: NodeReport,
}

impl Quay {
    fn new(dir: &Path, name: &str, gpu: bool) -> Self {
        let home = dir.join(name);
        fs::create_dir(&home).unwrap();
        let (slots, left) = Slots::open(&home.join("slots"), 2).unwrap();
        assert!(left.is_empty());
        let mut capabilities = node::capabilities(slots.max(), BTreeSet::new()).unwrap();
        // The computer that runs this test may be busy or have a real card.
        capabilities.gpus = gpu
            .then(|| Gpu {
                name: "sonar".into(),
                memory: 24 << 30,
                labels: ["cuda".into()].into(),
            })
            .into_iter()
            .collect();
        let mut pressure = node::pressure(&home, 0, slots.max(), false).unwrap();
        pressure.cpu_percent = 10;
        pressure.memory_available = pressure.memory_total;
        pressure.disk_available = pressure.disk_total;
        Self {
            store: LargeFiles::built_in(home.join("large-files")),
            slots,
            admission: Admission::new(Watermarks::default()).unwrap(),
            report: NodeReport {
                capabilities,
                pressure,
                jobs: BTreeSet::new(),
            },
        }
    }

    /// What it tells the hub now.
    fn report(&mut self, change: impl FnOnce(&mut NodeReport)) -> NodeReport {
        self.report.pressure.active_slots = self.slots.active();
        change(&mut self.report);
        self.admission.observe(&self.report.pressure);
        self.report.clone()
    }

    fn take(&self, job: &str) -> Result<Slot, BTreeSet<Overload>> {
        self.admission.admit()?;
        self.slots
            .acquire(job)
            .map_err(|_| [Overload::Slots].into())
    }
}

/// A server with one commit on `main`.
fn server(dir: &Path) -> PathBuf {
    git(
        dir,
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            "origin.git",
        ],
    );
    git(dir, &["clone", "--quiet", "origin.git", "seed"]);
    let seed = dir.join("seed");
    identify(&seed);
    fs::write(seed.join("log.txt"), "calm\n").unwrap();
    git(&seed, &["add", "--all"]);
    git(&seed, &["commit", "--quiet", "-m", "Start"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    dir.join("origin.git")
}

fn identify(folder: &Path) {
    git(folder, &["config", "user.name", "Harbour"]);
    git(folder, &["config", "user.email", "harbour@localhost"]);
}

fn on(name: &str) -> Placed {
    Placed::On(name.into())
}

#[tokio::test]
async fn a_job_is_placed_shed_moved_finished_and_merged() {
    let dir = tempfile::tempdir().unwrap();
    let origin = server(dir.path());
    let mut pier = Quay::new(dir.path(), "pier", true);
    let mut mole = Quay::new(dir.path(), "mole", true);
    let mut shed = Quay::new(dir.path(), "shed", false);
    let mut hub = Roster::new(BestFit, Watermarks::default()).unwrap();
    hub.report("pier", pier.report(|_| {}));
    hub.report("shed", shed.report(|_| {}));

    // Only the pier has the card. A job for another system goes nowhere.
    let sonar = Requirements {
        gpu: Some(GpuNeed {
            memory: 16 << 30,
            labels: ["cuda".into()].into(),
        }),
        ..Requirements::default()
    };
    assert_eq!(hub.offer("survey", sonar.clone()), on("pier"));
    let foreign = Requirements {
        os: Some("plan9".into()),
        ..Requirements::default()
    };
    match hub.offer("foreign", foreign) {
        Placed::Waiting(why) => assert!(why.impossible() && why.unfit.len() == 2),
        placed => panic!("{placed:?}"),
    }
    assert!(hub.ended("foreign"));

    // Two jobs of one repository on the pier.
    let near = Requirements {
        affinity: Some(Affinity::Prefer("pier".into())),
        ..Requirements::default()
    };
    assert_eq!(hub.offer("paint", near.clone()), on("pier"));
    let (survey, paint) = (pier.take("survey").unwrap(), pier.take("paint").unwrap());
    let open = Outbound::open(&OutboundPolicy::default(), "/unused".into()).unwrap();
    for slot in [&survey, &paint] {
        let clone = slot
            .command("git", &open)
            .args(["clone", "--quiet", origin.to_str().unwrap(), "."])
            .status();
        assert!(clone.unwrap().success());
        identify(&slot.work());
    }
    fs::write(paint.work().join("log.txt"), "fresh paint\n").unwrap();
    let work = survey.work();
    git(&work, &["switch", "--quiet", "-c", "survey"]);
    fs::write(work.join("depth.txt"), "twelve\n").unwrap();
    git(&work, &["add", "--all"]);
    git(&work, &["commit", "--quiet", "-m", "Measure the depth"]);
    fs::write(work.join("log.txt"), "half a sentence").unwrap();
    fs::write(work.join("sound.raw"), vec![5; 1 << 20]).unwrap();
    fs::write(work.join(".git/info/exclude"), "sound.raw\n").unwrap();
    let state = survey.tmp().join("session");
    fs::create_dir(&state).unwrap();
    fs::write(state.join("journal.jsonl"), "turn 4\n").unwrap();

    // The pier is overloaded. New work goes elsewhere and nothing is dropped.
    let jobs = |report: &mut NodeReport| {
        report.jobs = ["survey".into(), "paint".into()].into();
        report.pressure.cpu_percent = 400;
    };
    hub.report("pier", pier.report(jobs));
    assert!(pier.take("late").err().unwrap().contains(&Overload::Cpu));
    assert_eq!(hub.offer("rope", near), on("shed"));

    // Its owner takes the pier out of service, so the survey moves on.
    let notes = Notes {
        next_action: "finish the sentence".into(),
        ..Notes::default()
    };
    let limits = ParcelLimits::default();
    let contents = Contents {
        job: "survey",
        notes: &notes,
        work: &work,
        files: &["sound.raw".into()],
        session: Some((&state, &["journal.jsonl".into()])),
    };
    let packed = pack(&pier.store, contents, &limits).await.unwrap();
    let parcel = serde_json::to_string(&packed.parcel).unwrap();
    let parcel: Parcel = serde_json::from_str(&parcel).unwrap();
    hub.report("mole", mole.report(|_| {}));
    drop(
        carry(&parcel, &pier.store, &mole.store, &limits)
            .await
            .unwrap(),
    );
    assert_eq!(survey.finish_sent(&work).unwrap(), Finished::Removed);
    assert_eq!(hub.requeue("survey"), Some(on("mole")));
    // The neighbour still has what it had not sent.
    let paint = paint.work().join("log.txt");
    assert_eq!(fs::read(paint).unwrap(), b"fresh paint\n");

    let slot = mole.take("survey").unwrap();
    let moved = unpack(&mole.store, &parcel, &slot.work().join("job"), &limits)
        .await
        .unwrap();
    let read = |path: PathBuf| fs::read_to_string(path).unwrap();
    assert_eq!(read(moved.work.join("log.txt")), "half a sentence");
    assert_eq!(read(moved.session.join("journal.jsonl")), "turn 4\n");
    assert_eq!(parcel.notes.next_action, "finish the sentence");

    // It goes on, and the harbour's own checks decide about the merge.
    identify(&moved.work);
    git(
        &moved.work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    fs::write(moved.work.join("log.txt"), "a whole sentence\n").unwrap();
    git(&moved.work, &["commit", "--quiet", "--all", "-m", "Finish"]);
    let checkout = Checkout::open(&moved.work, "origin").unwrap();
    checkout.fetch("main").unwrap();
    assert_eq!(checkout.conflicts("main").unwrap(), Vec::<String>::new());
    let head = checkout.push("survey", None).unwrap().commit;
    let run = |commit: &str, state| CheckRun {
        name: "tide table".into(),
        source: "harbour".into(),
        commit: commit.into(),
        order: 1,
        state,
    };
    let required = Required::Named(["tide table".into()].into());
    let old = git(&moved.work, &["rev-parse", "HEAD^"]);
    // A pass on the commit before does not count.
    let runs = std::sync::Mutex::new(vec![run(&old, CheckState::Passed)]);
    let host = Branches {
        checkout,
        base: "main".into(),
        runs: |_: &str| runs.lock().unwrap().clone(),
    };
    assert!(land(&host, "survey", &head, &required).await.is_err());
    runs.lock().unwrap().push(run(&head, CheckState::Passed));
    let landed = land(&host, "survey", &head, &required).await.unwrap();
    assert_eq!(git(&origin, &["rev-parse", "main"]), landed.merge_commit);
    assert_eq!(git(&origin, &["show", "main:log.txt"]), "a whole sentence");
    // Its answer was lost, so the harbour asks again and nothing merges twice.
    let again = land(&host, "survey", &head, &required).await.unwrap();
    assert!(again.already && !landed.already);
    assert_eq!(again.merge_commit, landed.merge_commit);

    // A commit that comes after the checks is not what they passed.
    fs::write(moved.work.join("log.txt"), "one more sentence\n").unwrap();
    git(&moved.work, &["commit", "--quiet", "--all", "-m", "Add"]);
    let checked = host.checkout.push("more", None).unwrap().commit;
    runs.lock().unwrap().push(run(&checked, CheckState::Passed));
    fs::write(moved.work.join("log.txt"), "a late sentence\n").unwrap();
    git(&moved.work, &["commit", "--quiet", "--all", "-m", "Late"]);
    let late = host.checkout.push("more", Some(&checked)).unwrap().commit;
    let moved_on = land(&host, "more", &checked, &required).await;
    assert!(matches!(moved_on, Err(NotLanded::Moved { now }) if now == late));
    assert_eq!(git(&origin, &["rev-parse", "main"]), landed.merge_commit);
    assert!(hub.ended("survey"));
    hub.report("shed", shed.report(|_| {}));
    assert_eq!(slot.finish_sent(&moved.work).unwrap(), Finished::Removed);
}
