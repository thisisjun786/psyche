// SPDX-License-Identifier: MIT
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
