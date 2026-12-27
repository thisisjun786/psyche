// SPDX-License-Identifier: MIT
use super::*;
use std::{
    collections::VecDeque,
    io::Write,
    process::Command,
    sync::mpsc,
    time::{Duration, SystemTime},
};
use tokio::sync::watch;

const POINT: &str = "ICARUS_LATE_CHILD_APPEND";
const LIMIT: Duration = Duration::from_secs(8);
const AFTER_APPEND: i32 = 86;
pub(super) const AT_GATE: i32 = 87;

pub(super) struct Disk {
    dir: PathBuf,
    turns: Option<watch::Sender<VecDeque<bool>>>,
}

impl Disk {
    pub fn new(dir: &Path, kill: Option<usize>) -> Self {
        // Control and recovery run freely. During fault injection reproduce
        // only which journal writes next, including across a gate restart.
        let turns = kill.map(|point| {
            let done = fs::read_to_string(dir.join("trace"))
                .unwrap_or_default()
                .lines()
                .count();
            let order = fs::read_to_string(dir.join("order")).unwrap();
            let turns = order
                .lines()
                .take(point)
                .skip(done)
                .map(|batch| batch.starts_with("parent:"))
                .collect();
            watch::channel(turns).0
        });
        Self {
            dir: dir.into(),
            turns,
        }
    }

    pub fn store(&self, key: &SessionKey) -> Result<Journal, StoreError> {
        let file = FileStore::open(self.dir.join(&key.name))
            .map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(Journal {
            file,
            dir: self.dir.clone(),
            root: key == &parent(),
            turns: self.turns.clone(),
        })
    }
}

pub(super) struct Journal {
    file: FileStore,
    dir: PathBuf,
    root: bool,
    turns: Option<watch::Sender<VecDeque<bool>>>,
}

impl Store for Journal {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.file.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            if let Some(turns) = &self.turns {
                turns
                    .subscribe()
                    .wait_for(|queue| queue.front() == Some(&self.root))
                    .await
                    .unwrap();
            }
            let who = if self.root { "parent" } else { "child" };
            let mut labels = vec![];
            for line in lines {
                let raw: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                let item = &raw["item"];
                let label = item["data"]["event"]
                    .as_str()
                    .or_else(|| item["kind"].as_str())
                    .unwrap_or(if raw["launched"].is_object() {
                        "launch"
                    } else {
                        "begin"
                    });
                labels.push(label.to_owned());
            }
            let batch = format!("{who}:{}", labels.join("+"));
            let mut starts = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.dir.join("append-starts"))
                .unwrap();
            let start = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap();
            writeln!(
                starts,
                "{batch} after={after} unix_ms={}",
                start.as_millis()
            )
            .unwrap();
            let seq = self.file.append(writer, after, lines).await?;
            if self.root {
                for label in labels {
                    match label.as_str() {
                        "child_started" => {
                            fs::File::create_new(self.dir.join("started")).unwrap();
                        }
                        "answer" => {
                            fs::rename(self.dir.join("candidate"), self.dir.join("accepted"))
                                .unwrap();
                        }
                        _ => {}
                    }
                }
            }
            // Record the actual batch before releasing the other writer.
            let mut trace = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.dir.join("trace"))
                .unwrap();
            writeln!(trace, "{batch}").unwrap();
            if let Some(turns) = &self.turns {
                turns.send_modify(|queue| {
                    assert_eq!(queue.pop_front(), Some(self.root));
                    if queue.is_empty() {
                        std::process::exit(AFTER_APPEND);
                    }
                });
            }
            Ok(seq)
        })
    }
}

fn boundaries(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("trace"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn stall(dir: &Path) -> (String, bool) {
    // A blocked first append has no completed trace yet.
    let trace = fs::read_to_string(dir.join("trace")).unwrap_or_default();
    let completed: Vec<_> = trace.lines().collect();
    let starts = fs::read_to_string(dir.join("append-starts")).unwrap_or_default();
    match starts.lines().nth(completed.len()) {
        Some(line) => (format!("{completed:?}; unfinished append: {line}"), true),
        None => (format!("{completed:?}; no unfinished append"), false),
    }
}

fn host(name: &str, dir: &Path, point: usize) -> i32 {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .current_dir(dir)
        .env(POINT, point.to_string())
        .output()
        .unwrap();
    let code = output.status.code();
    assert!(
        matches!(code, Some(0 | AT_GATE | AFTER_APPEND)),
        "{name} append {point}, {}:\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    code.unwrap()
}

// An exit at the model or permission gate is part of the scenario. Continue counting
// through that reopen until the requested physical write is reached.
fn play(name: &str, dir: &Path, point: usize) -> i32 {
    match host(name, dir, point) {
        AT_GATE => host(name, dir, point),
        other => other,
    }
}

pub(super) async fn sweep(name: &str, drive: impl AsyncFn(&Path, Option<usize>)) {
    if let Ok(point) = std::env::var(POINT) {
        let n = point.parse::<usize>().unwrap();
        let dir = std::env::current_dir().unwrap();
        // Keep a watchdog independent of the executor in this host.
        let (done, wait) = mpsc::channel::<()>();
        let scene = name.to_owned();
        let path = dir.clone();
        std::thread::spawn(move || {
            if wait.recv_timeout(LIMIT) == Err(mpsc::RecvTimeoutError::Timeout) {
                let (message, unfinished) = stall(&path);
                if unfinished {
                    eprintln!("{scene} stalled at {message}");
                    std::process::exit(101);
                }
            }
        });
        tokio::time::timeout(LIMIT, drive(&dir, (n != 0).then_some(n)))
            .await
            .unwrap_or_else(|_| panic!("{name} stalled at {}", stall(&dir).0));
        drop(done);
        return;
    }
    let control = tempfile::tempdir().unwrap();
    assert_eq!(play(name, control.path(), 0), 0);
    let path = boundaries(control.path());
    assert!(!path.is_empty());
    for (index, label) in path.iter().enumerate() {
        let point = index + 1;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("order"), path.join("\n")).unwrap();
        eprintln!("{name} append {point} {label}");
        assert_eq!(play(name, dir.path(), point), AFTER_APPEND);
        assert_eq!(boundaries(dir.path()), path[..point]);
        assert_eq!(play(name, dir.path(), 0), 0);
    }
}
