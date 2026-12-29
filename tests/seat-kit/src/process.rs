// SPDX-License-Identifier: AGPL-3.0-only
use std::{
    env,
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const DIR: &str = "SEAT_KIT_CHILD_DIR";
const CUT: &str = "SEAT_KIT_CUT";
const LIMIT: Duration = Duration::from_secs(15);

pub fn child_dir() -> Option<std::path::PathBuf> {
    env::var_os(DIR).map(Into::into)
}

fn emit(event: &str) {
    println!("\nseat-kit:{event}");
}

pub fn pause(event: &str) -> ! {
    emit(event);
    thread::sleep(LIMIT * 2);
    panic!("parent did not kill child at {event}");
}

/// The return marker deliberately precedes delivery of the receipt.
pub fn operation(body: impl FnOnce() -> String) -> ! {
    let cut = env::var(CUT).unwrap();
    if cut == "before" {
        pause("before");
    }
    let start = Instant::now();
    emit("during");
    let receipt = body();
    if cut == "returned" {
        pause("returned");
    }
    pause(&format!(
        "reported {} {receipt}",
        start.elapsed().as_nanos()
    ));
}

pub fn barrier() {
    emit("ready");
    let mut input = String::new();
    std::io::stdin().read_line(&mut input).unwrap();
    assert_eq!(input, "go\n");
}

pub struct Worker {
    child: Child,
    events: Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(e) = self.child.kill().and_then(|()| self.child.wait()) {
            eprintln!("reaping worker: {e}");
        }
        if self.reader.take().unwrap().join().is_err() {
            eprintln!("worker pipe failed");
        }
    }
}

impl Worker {
    pub fn spawn(dir: &Path, cut: &str) -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
            .env(DIR, dir)
            .env(CUT, cut)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if let Some(event) = line.unwrap().strip_prefix("seat-kit:") {
                    tx.send(event.to_owned()).unwrap();
                }
            }
        });
        Self {
            child,
            events,
            reader: Some(reader),
        }
    }

    pub fn go(&mut self) {
        self.child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    }

    pub fn event(&self) -> String {
        self.events
            .recv_timeout(LIMIT)
            .expect("worker stopped making progress")
    }

    pub fn kill(mut self) -> String {
        self.child.kill().unwrap();
        assert_eq!(
            self.child.wait().unwrap().signal(),
            Some(9),
            "expected SIGKILL"
        );
        // Read through EOF. A timer can lose the race with a receipt.
        self.events.iter().last().unwrap_or_default()
    }
}

pub struct Outcome {
    pub phase: String,
    pub receipt: Option<String>,
}

const EXTRA_SAMPLES: u64 = 8;

// A completed call reports its duration in nanoseconds. A kill during the call does not.
fn timed_samples(
    name: &str,
    mut seed: u64,
    samples: u64,
    mut elapsed: u64,
    mut sample: impl FnMut(u64) -> Option<u64>,
) {
    let mut hit = false;
    for i in 0..samples {
        // Jitter within each stratum of the measured operation duration.
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let fraction = i * 1000 + (seed >> 32) % 1000;
        let delay = elapsed * fraction / (samples * 1000);
        eprintln!("{name} sample={i} delay_ns={delay}");
        if let Some(reported) = sample(delay) {
            // A slow first call (or another outlier) must not stretch later delays.
            elapsed = elapsed.min(reported);
        } else {
            hit = true;
        }
    }
    if !hit {
        // Even the earliest stratum can be too late once the parent is scheduled.
        for i in samples..samples + EXTRA_SAMPLES {
            eprintln!("{name} sample={i} delay_ns=0");
            if sample(0).is_none() {
                break;
            }
        }
    }
}

pub fn sweep<T>(name: &str, setup: impl Fn(&Path) -> T, verify: impl Fn(&Path, Outcome, T)) {
    let seed = env::var("SEAT_KIT_SEED").map_or(137_u64, |s| s.parse().unwrap());
    let samples = if env::var_os("SEAT_KIT_LONG").is_some() {
        80
    } else {
        8
    };
    eprintln!("{name} seed={seed} samples={samples}");
    let mut counts = [0; 4];
    let phases = ["reported", "before", "returned", "during"];
    let mut sample = |cut: &str, delay: u64| {
        let dir = tempfile::tempdir().unwrap();
        let initial = setup(dir.path());
        let child = Worker::spawn(dir.path(), cut);
        let mut event = child.event();
        if cut == "during" {
            assert_eq!(event, "during");
            if delay != 0 {
                thread::sleep(Duration::from_nanos(delay));
            }
        } else if event == "during" {
            event = child.event();
        }
        let tail = child.kill();
        if !tail.is_empty() {
            event = tail;
        }
        let mut parts = event.splitn(3, ' ');
        let phase = parts.next().unwrap();
        if cut != "during" {
            assert_eq!(phase, cut);
        } else {
            assert!(matches!(phase, "during" | "reported"));
        }
        let elapsed = parts.next().map(|ns| ns.parse::<u64>().unwrap());
        assert_eq!(phase == "reported", elapsed.is_some());
        counts[phases.iter().position(|&p| p == phase).unwrap()] += 1;
        verify(
            dir.path(),
            Outcome {
                phase: phase.into(),
                receipt: parts.next().map(String::from),
            },
            initial,
        );
        dir.close().unwrap();
        elapsed
    };
    let elapsed = sample("reported", 0).unwrap();
    sample("before", 0);
    sample("returned", 0);
    timed_samples(name, seed, samples, elapsed, |delay| {
        sample("during", delay)
    });
    for (phase, count) in phases.into_iter().zip(counts) {
        eprintln!("{name} SIGKILL {phase}={count}");
    }
    assert!(
        !counts.contains(&0),
        "{name} missed a phase: {phases:?} counts={counts:?}"
    );
}

#[test]
fn slow_first_call_does_not_set_every_delay() {
    let mut attempts = 0;
    let mut during = 0;
    timed_samples("batch", 137, 8, 290_000_000, |delay| {
        attempts += 1;
        if delay < 5_000_000 {
            during += 1;
            None
        } else {
            Some(5_000_000)
        }
    });
    assert_eq!(attempts, 8);
    assert!(during > 0, "all planned kills missed the shorter calls");
}

#[test]
fn extra_samples_stop_at_the_first_during_kill() {
    let mut attempts = 0;
    timed_samples("batch", 137, 80, 5_000_000, |delay| {
        attempts += 1;
        if attempts > 80 {
            assert_eq!(delay, 0);
        }
        (attempts != 82).then_some(5_000_000)
    });
    assert_eq!(attempts, 82);
}

#[test]
fn an_uninterruptible_call_exhausts_the_extra_samples() {
    let mut attempts = 0;
    timed_samples("batch", 137, 8, 1, |_| {
        attempts += 1;
        Some(1)
    });
    assert_eq!(attempts, 8 + EXTRA_SAMPLES);
}
