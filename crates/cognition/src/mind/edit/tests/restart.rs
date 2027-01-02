// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::commit::RecordReader;
use std::{
    env, fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const DIR: &str = "MOIRAI_EDIT_KILL_DIR";
const CUT: &str = "MOIRAI_EDIT_KILL_CUT";

pub(super) fn pause(dir: &Path) {
    if env::var_os(DIR).is_some() {
        fs::File::create_new(dir.join("paused")).unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        panic!("child resumed");
    }
}

fn interrupt(f: &Fixture, cut: &str) {
    let mut child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "mind::edit::tests::restart::recover_at_each_boundary",
        ])
        .env(DIR, &f.dir)
        .env(CUT, cut)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !f.dir.join("paused").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before {cut}"
        );
        if start.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("child stalled at {cut}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );
}

#[test]
fn recover_at_each_boundary() {
    if let Some(dir) = env::var_os(DIR) {
        let dir = PathBuf::from(dir);
        let mut seat = seat::Seat::open(&dir);
        let journal = Journal::new("second", "서울");
        match env::var(CUT).unwrap().as_str() {
            "before" => pause(&dir),
            "between" => seat.pause_after_commit = true,
            "after" => {}
            _ => panic!("invalid cut"),
        }
        block(Edits(Arc::new(seat)).correct(&owner(), &journal, journal.edit(1, 1))).unwrap();
        assert_eq!(env::var(CUT).unwrap(), "after");
        pause(&dir);
        return;
    }
    for (cut, count) in [("before", 1), ("between", 2), ("after", 3)] {
        let f = setup(Kind::Fact);
        interrupt(&f, cut);
        assert_eq!(f.receipts().len(), count);
        if cut == "between" {
            let rows = f.list().claims;
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|r| r.replaced_by.is_none()));
            let other = Journal::new("other", "Prague");
            assert_eq!(
                block(f.edits.correct(&owner(), &other, other.edit(1, 2))),
                Err(Error::Replaced)
            );
            assert_eq!(f.receipts().len(), 2);
            write(&*f.seat, "unrelated", vec![]);
        }
        let reopened = Edits(Arc::new(seat::Seat::open(&f.dir)));
        let mut retry = f.journal.edit(1, 1);
        retry.now = At(60_000);
        assert_eq!(block(reopened.correct(&owner(), &f.journal, retry)), Ok(2));
        assert_eq!(f.correct(), Ok(2));
        assert_eq!(f.receipts().len(), 3 + usize::from(cut == "between"));
        assert_eq!(f.list().claims[0].replaced_by, Some(2));
    }
}

#[test]
fn original_falls_between_steps_and_new_words_stand_alone() {
    let f = setup(Kind::Fact);
    interrupt(&f, "between");
    f.seat.withdraw("first").unwrap();
    assert_eq!(f.correct(), Ok(2));
    assert_eq!(f.correct(), Ok(2));
    let rows = f.list().claims;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].claim.text, "서울");
    assert_eq!(f.receipts().len(), 2);
    assert_eq!(block(f.seat.read(NAME, &owner(), 0, 10)).unwrap().len(), 1);
}
