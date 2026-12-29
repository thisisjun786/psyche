// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_outlets::{
    Store,
    store::{Opened, StoreError, Writer},
};
use std::{
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Clone)]
pub(super) struct Disk {
    dir: PathBuf,
    kill: usize,
    pub count: Arc<AtomicUsize>,
}

impl Disk {
    pub fn new(dir: &Path, kill: usize) -> Self {
        Self {
            dir: dir.into(),
            kill,
            count: Arc::default(),
        }
    }

    pub fn store(&self, key: &SessionKey) -> Result<Journal, StoreError> {
        let file = FileStore::open(self.dir.join(&key.name))
            .map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(Journal(file, self.clone()))
    }
}

pub(super) struct Journal(FileStore, Disk);
impl Store for Journal {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.0.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let seq = self.0.append(writer, after, lines).await?;
            if self.1.count.fetch_add(1, Ordering::Relaxed) + 1 == self.1.kill {
                eprintln!("exiting after {} seq {seq}", writer.key().name);
                std::process::exit(86);
            }
            Ok(seq)
        })
    }
}

pub(super) fn crash(name: &str, dir: &Path, seed: u64, format: Format, point: usize) {
    let mut host = Command::new(std::env::current_exe().unwrap());
    if format == Format::Responses {
        host.env("ICARUS_RESPONSES", "1");
    } else {
        host.env_remove("ICARUS_RESPONSES");
    }
    let output = host
        .args(["--exact", name, "--nocapture"])
        .current_dir(dir)
        .env("ICARUS_SEED", seed.to_string())
        .env("ICARUS_RANDOM_APPEND", point.to_string())
        .output()
        .unwrap();
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(86));
}
