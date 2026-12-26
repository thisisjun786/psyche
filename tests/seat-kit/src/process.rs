// SPDX-License-Identifier: MIT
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

pub fn sweep<T>(name: &str, setup: impl Fn(&Path) -> T, verify: impl Fn(&Path, Outcome, T)) {
    let mut seed = env::var("SEAT_KIT_SEED").map_or(137_u64, |s| s.parse().unwrap());
    let samples = if env::var_os("SEAT_KIT_LONG").is_some() {
        80
    } else {
        8
    };
    eprintln!("{name} seed={seed} samples={samples}");
    let mut counts = [0; 4];
    let phases = ["reported", "before", "returned", "during"];
    let mut elapsed = 0;
    for i in 0..samples + 3 {
        let dir = tempfile::tempdir().unwrap();
        let initial = setup(dir.path());
        let cut = phases[i.min(3)];
        let child = Worker::spawn(dir.path(), cut);
        let mut event = child.event();
        if cut == "during" {
            assert_eq!(event, "during");
            // Jitter within each stratum of the measured operation duration.
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let fraction = u64::try_from(i - 3).unwrap() * 1000 + (seed >> 32) % 1000;
            let delay = elapsed * fraction / (u64::try_from(samples).unwrap() * 1000);
            eprintln!("{name} sample={} delay_ns={delay}", i - 3);
            thread::sleep(Duration::from_nanos(delay));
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
        }
        if i == 0 {
            elapsed = parts.next().unwrap().parse::<u64>().unwrap();
        } else {
            parts.next();
        }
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
    }
    for (phase, count) in phases.into_iter().zip(counts) {
        eprintln!("{name} SIGKILL {phase}={count}");
    }
    assert!(!counts.contains(&0), "{name} missed a phase");
}
