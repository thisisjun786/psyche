// SPDX-License-Identifier: AGPL-3.0-only
use std::{env, fs, path::PathBuf};
use uuid::Uuid;

pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new() -> Self {
        let root = env::temp_dir().join(format!("psyche-recovery-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
