// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{
    io::Write,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const POINT: &str = "ICARUS_OVERLAP_APPEND";
const AFTER_APPEND: i32 = 86;

#[derive(Clone)]
pub(super) struct Factory {
    script: Arc<model::Script>,
    kill: Option<usize>,
    writes: Arc<AtomicUsize>,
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
            // No yield between the durable append and process exit on this
            // current-thread runtime. Count batches across every journal.
            let script = &self.factory.script;
            let dir = &script.dir;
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
                    fs::rename(dir.join("candidate"), dir.join("accepted")).unwrap();
                    if line.0.contains(ACK) {
                        fs::File::create_new(dir.join("ack")).unwrap();
                        script.acknowledged.notify_one();
                    }
                }
            }
            // Strip the nonce but keep the child label in the control trace.
            let who = writer.key().name.rsplit_once('-').map_or("parent", |p| p.0);
            let mut trace = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("trace"))
                .unwrap();
            writeln!(trace, "{who}:{}", labels.join("+")).unwrap();
            let count = self.factory.writes.fetch_add(1, Ordering::Relaxed) + 1;
            if self.factory.kill == Some(count) {
                std::process::exit(AFTER_APPEND);
            }
            Ok(seq)
        })
    }
}

fn trace(dir: &Path) -> String {
    fs::read_to_string(dir.join("trace")).unwrap_or_default()
}

pub(super) async fn sweep(name: &str, scene: Scene) {
    let drive = async |dir: &Path, kill| {
        tokio::time::timeout(Duration::from_secs(8), scene.run(dir, kill))
            .await
            .unwrap_or_else(|_| panic!("{name} stalled at {kill:?}\n{}", trace(dir)));
    };
    if let Ok(point) = std::env::var(POINT) {
        let dir = std::env::current_dir().unwrap();
        drive(&dir, Some(point.parse().unwrap())).await;
        return;
    }
    let control = tempfile::tempdir().unwrap();
    drive(control.path(), None).await;
    let path = trace(control.path());
    assert!(!path.is_empty());
    let mut prefix = String::new();
    for (index, batch) in path.lines().enumerate() {
        let point = index + 1;
        let dir = tempfile::tempdir().unwrap();
        eprintln!("{name} append {point} {batch}");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .current_dir(dir.path())
            .env(POINT, point.to_string())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(AFTER_APPEND),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        prefix.push_str(batch);
        prefix.push('\n');
        assert_eq!(trace(dir.path()), prefix);
        drive(dir.path(), None).await;
    }
}
