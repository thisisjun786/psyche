// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::io::Write;
#[path = "../common/write_order.rs"]
mod write_order;
pub(super) use write_order::AFTER_APPEND;
use write_order::WriteOrder;

#[derive(Clone)]
pub(super) struct Factory {
    dir: PathBuf,
    turns: WriteOrder,
    script: Arc<model::Script>,
}
impl Factory {
    pub fn new(dir: &Path, kill: Option<usize>, script: Arc<model::Script>) -> Self {
        Self {
            dir: dir.into(),
            turns: WriteOrder::new(dir, kill),
            script,
        }
    }
    pub fn store(&self, key: &SessionKey) -> Result<Disk, StoreError> {
        let file = FileStore::open(self.dir.join(&key.name))
            .map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(Disk {
            file,
            root: key == &parent(),
            factory: self.clone(),
        })
    }
}
pub(super) struct Disk {
    file: FileStore,
    root: bool,
    factory: Factory,
}
impl Store for Disk {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.file.open(key)
    }
    fn append<'a>(
        &'a self,
        w: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let f = &self.factory;
            f.turns.before(self.root).await;
            let seq = self.file.append(w, after, lines).await?;
            let mut labels = vec![];
            for line in lines {
                let raw: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                let item = &raw["item"];
                let label = item["data"]["event"]
                    .as_str()
                    .or_else(|| item["kind"].as_str())
                    .unwrap_or_else(|| {
                        if raw["allowed"].is_array() {
                            "begin"
                        } else if raw["launched"].is_object() {
                            "launch"
                        } else {
                            "note"
                        }
                    });
                labels.push(label.to_owned());
                if !self.root {
                    continue;
                }
                match label {
                    "words" if line.0.contains(URGENT) && f.script.scene == Scene::Overflow => {
                        // Exit 8 occurs here, before say returns to the caller.
                        assert!(
                            !f.script
                                .held
                                .lock()
                                .unwrap()
                                .as_ref()
                                .unwrap()
                                .is_cancelled()
                        );
                        overflow::record(&f.dir, "words");
                    }
                    "child_started" => fs::write(f.dir.join("start-synced"), []).unwrap(),
                    "shortened" => {
                        if f.script.scene == Scene::Overflow {
                            overflow::record(&f.dir, "cut");
                        }
                        let path = f.dir.join("front");
                        if path.exists() {
                            fs::remove_file(path).unwrap();
                        }
                    }
                    "answer" => {
                        if let Some(front) = f.script.candidate.lock().unwrap().take() {
                            fs::write(f.dir.join("front"), front).unwrap();
                        }
                        if line.0.contains(ACK) {
                            fs::write(f.dir.join("ack"), []).unwrap();
                            f.script.release.notify_one();
                        }
                    }
                    _ => {}
                }
            }
            let mut trace = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(f.dir.join("trace"))
                .unwrap();
            writeln!(
                trace,
                "{}:{}",
                if self.root { "parent" } else { "child" },
                labels.join("+")
            )
            .unwrap();
            f.turns.after(self.root);
            // A child write can fall between authorization and the shell's
            // launch receipt. Crash there before spawning the waiting shell,
            // just as we do when crashing at the authorization itself.
            if self.root && f.script.scene == Scene::Shell && labels.iter().any(|l| l == "begin") {
                f.turns.before(true).await;
            }
            Ok(seq)
        })
    }
}
