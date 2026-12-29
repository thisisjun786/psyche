// SPDX-License-Identifier: AGPL-3.0-only
use std::{path::Path, process::Command};

pub fn build(output: &Path) {
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "tests/external/worker.rs", "-o"])
            .arg(output)
            .status()
            .unwrap()
            .success()
    );
}
