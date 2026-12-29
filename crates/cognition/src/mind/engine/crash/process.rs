// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Claimed, Commit, Cut, HOLD, NOW, Seat, Todo, Worker, block, drive, fixture, owner, snapshot,
    uninterrupted,
};
use psyche_outlets::At;
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const DIR: &str = "PSYCHE_ENGINE_CRASH_DIR";
const MODE: &str = "PSYCHE_ENGINE_CRASH_MODE";

pub(super) struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let dir = env::temp_dir().join(format!("engine-crash-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("remove {:?}: {e}", self.0);
        }
    }
}

pub(super) fn child() -> Option<(PathBuf, Cut)> {
    let dir = PathBuf::from(env::var_os(DIR)?);
    let cut = serde_json::from_str(&env::var(MODE).unwrap()).unwrap();
    Some((dir, cut))
}

pub(super) fn pause(dir: &Path) -> ! {
    if let Some((child, Cut::Kill(index, _))) = child() {
        assert_eq!(dir, child.as_path());
        pause_step(index);
        panic!("driver survived kill inside commit");
    }
    std::panic::resume_unwind(Box::new(super::Interrupted))
}

// A unique marker proves the child reached this step. It cannot advance
// until the parent either writes a byte or kills it.
pub(super) fn pause_step(index: usize) {
    let dir = PathBuf::from(env::var_os(DIR).unwrap());
    fs::File::create_new(dir.join(index.to_string())).unwrap();
    std::io::stdin().read_exact(&mut [0]).unwrap();
}

struct Driver(Child);

impl Drop for Driver {
    fn drop(&mut self) {
        if let Err(e) = self.0.kill() {
            eprintln!("kill child: {e}");
        }
        if let Err(e) = self.0.wait() {
            eprintln!("reap child: {e}");
        }
    }
}

impl Driver {
    fn spawn(dir: &Path, cut: Cut) -> Self {
        let (_, module) = module_path!().split_once("::").unwrap();
        Self::test(
            dir,
            cut,
            &format!("{module}::two_processes_contend_for_every_step"),
        )
    }

    fn test(dir: &Path, cut: Cut, test: &str) -> Self {
        Self(
            Command::new(env::current_exe().unwrap())
                .arg("--exact")
                .arg(test)
                .env(DIR, dir)
                .env(MODE, serde_json::to_string(&cut).unwrap())
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    fn wait_until(&mut self, marker: Option<&Path>) -> Option<ExitStatus> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(marker.is_none(), "child exited before {marker:?}: {status}");
                return Some(status);
            }
            if marker.is_some_and(Path::exists) {
                return None;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "child stalled at {marker:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn paused(&mut self, dir: &Path, index: usize) {
        assert!(
            self.wait_until(Some(&dir.join(index.to_string())))
                .is_none()
        );
    }
}

pub(super) fn kill(dir: &Path, cut: Cut, index: usize) {
    terminate(Driver::spawn(dir, cut), dir, cut, index);
}

pub(super) fn kill_current_test(dir: &Path, index: usize) {
    let test = thread::current();
    let driver = Driver::test(dir, Cut::None, test.name().unwrap());
    terminate(driver, dir, Cut::None, index);
}

fn terminate(mut driver: Driver, dir: &Path, cut: Cut, index: usize) {
    driver.paused(dir, index);
    driver.0.kill().unwrap();
    let status = driver.wait_until(None).unwrap();
    assert!(!status.success(), "{cut:?}");
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9),
        "{cut:?}"
    );
}

#[test]
fn two_processes_contend_for_every_step() {
    if let Some((dir, cut)) = child() {
        drive(&dir, cut, NOW).unwrap();
        return;
    }
    let expected = uninterrupted();
    let scratch = Scratch::new();
    let dir = &scratch.0;
    let mut driver = Driver::spawn(dir, Cut::Contend);
    let seat = Arc::new(Seat::open(dir));
    let contender = fixture::engine(seat.clone());
    for (index, prefix) in expected.windows(2).enumerate() {
        driver.paused(dir, index);
        assert_eq!(snapshot(&seat), prefix[0]);
        let step = match block(contender.next(&owner(), NOW)).unwrap().unwrap() {
            Todo::Ask(step, _) | Todo::Ready(step, _) => step,
        };
        assert_eq!(step.key, prefix[1].done[index].1);
        assert_eq!(
            block(seat.claim(step, NOW, HOLD, 3)).unwrap(),
            Claimed::Held(At(NOW.0 + HOLD))
        );
        driver.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    }
    assert!(driver.wait_until(None).unwrap().success());
    assert!(block(contender.next(&owner(), NOW)).unwrap().is_none());
    assert_eq!(&snapshot(&seat), expected.last().unwrap());
}
