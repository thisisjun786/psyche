// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{io::Write, process::Command};

const EXIT_AFTER: &str = "ICARUS_TWO_LATE_WRITE";

#[derive(Clone)]
pub(super) struct Factory {
    script: Arc<model::Script>,
    kill: Option<usize>,
    writes: Arc<Mutex<usize>>,
}

impl Factory {
    pub fn new(script: Arc<model::Script>, kill: Option<usize>) -> Self {
        Self {
            script,
            kill,
            writes: Arc::default(),
        }
    }

    pub fn store(&self, key: &SessionKey) -> Result<Disk, StoreError> {
        let file = FileStore::open(self.script.dir.join(&key.name))
            .map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(Disk {
            file,
            factory: self.clone(),
        })
    }
}

pub(super) struct Disk {
    file: FileStore,
    factory: Factory,
}

impl Store for Disk {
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
            let seq = self.file.append(writer, after, lines).await?;
            let script = &self.factory.script;
            let mut count = self.factory.writes.lock().unwrap();
            *count += 1;
            let mut labels = vec![];
            for line in lines {
                let raw: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                let item = &raw["item"];
                let label = item["data"]["event"]
                    .as_str()
                    .or_else(|| item["kind"].as_str())
                    .unwrap_or("begin");
                labels.push(label.to_owned());
                if writer.key() == &parent() && label == "answer" {
                    let front = script.candidate.lock().unwrap().take().unwrap();
                    fs::write(script.dir.join("front"), front).unwrap();
                    if line.0.contains(ACK) {
                        fs::File::create_new(script.dir.join("ack")).unwrap();
                        script.acknowledged.notify_one();
                    }
                }
            }
            // Child names end in a fresh nonce. Compare the stable part only.
            let key = writer.key().name.rsplit_once('-').map_or("parent", |p| p.0);
            let mut trace = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(script.dir.join("trace"))
                .unwrap();
            writeln!(trace, "{key}:{}", labels.join("+")).unwrap();
            if self.factory.kill == Some(*count) {
                std::process::exit(86);
            }
            Ok(seq)
        })
    }
}

pub(super) async fn sweep(name: &str, format: Format, order: [usize; 2]) {
    let limit = Duration::from_secs(8);
    if let Ok(point) = std::env::var(EXIT_AFTER) {
        let dir = std::env::current_dir().unwrap();
        timeout(
            limit,
            run(&dir, format, order, Some(point.parse().unwrap())),
        )
        .await
        .expect("control stalled");
        return;
    }
    // One fresh process per physical append, including both child journals.
    // The first point past the end must complete the same path uninterrupted.
    let mut prefix = Vec::new();
    for point in 1.. {
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .current_dir(dir.path())
            .env(EXIT_AFTER, point.to_string())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let trace = fs::read_to_string(dir.path().join("trace"))
            .unwrap_or_else(|e| panic!("{name} {point}: {e}\n{stderr}"));
        let labels: Vec<_> = trace.lines().map(str::to_owned).collect();
        if output.status.code() != Some(86) {
            assert!(output.status.success(), "{name} {point}\n{trace}\n{stderr}");
            assert!(!prefix.is_empty());
            assert_eq!(labels, prefix);
            eprintln!("{name}: {} forced reopens passed", prefix.len());
            break;
        }
        assert_eq!(labels.len(), point);
        assert_eq!(&labels[..point - 1], prefix, "write order changed");
        prefix = labels;
        eprintln!("{name} reopening after {point} {}", prefix.last().unwrap());
        timeout(limit, run(dir.path(), format, order, None))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{name} {point} stalled\n{}",
                    fs::read_to_string(dir.path().join("trace")).unwrap()
                )
            });
    }
}
