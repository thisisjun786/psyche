// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::commit::Record;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

pub struct Example {
    path: PathBuf,
    cursor: u64,
    bodies: BTreeMap<u64, String>,
    skip_next: bool,
}

impl Example {
    pub fn open(path: &Path, broken: bool) -> Self {
        let (cursor, bodies) = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(e) if e.kind() == ErrorKind::NotFound => (0, BTreeMap::new()),
            Err(e) => panic!("cannot read {}: {e}", path.display()),
        };
        Self {
            path: path.to_owned(),
            cursor,
            bodies,
            skip_next: broken,
        }
    }

    fn checkpoint(&self) {
        // A killed writer can leave a pending file. Only the rename publishes it.
        let pending = self.path.with_added_extension("pending");
        let bytes = serde_json::to_vec(&(self.cursor, &self.bodies)).unwrap();
        let mut file = File::create(&pending).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        fs::rename(pending, &self.path).unwrap();
        #[cfg(unix)]
        File::open(self.path.with_file_name("."))
            .unwrap()
            .sync_all()
            .unwrap();
    }
}

impl seat_kit::Index for Example {
    fn cursor(&self) -> u64 {
        self.cursor
    }

    fn follow(&mut self, after: u64, rows: &[Record]) {
        for row in rows {
            if row.seq <= after || row.seq <= self.cursor {
                continue;
            }
            if !std::mem::take(&mut self.skip_next) {
                self.bodies.insert(row.seq, row.proposal.body.0.clone());
            }
            self.cursor = row.seq;
            self.checkpoint();
        }
    }

    fn search(&self, query: &str) -> Vec<u64> {
        self.bodies
            .iter()
            .filter_map(|(&seq, body)| body.contains(query).then_some(seq))
            .collect()
    }
}
