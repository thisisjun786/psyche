// SPDX-License-Identifier: AGPL-3.0-only
//! Runs the programs that the harbour's model writes, and nothing else.
#![forbid(unsafe_code)]
use std::process::ExitCode;

fn main() -> ExitCode {
    psys_kit::code_mode::worker_entry().unwrap_or_else(|| {
        eprintln!("This program runs the scripts of the harbour log.");
        ExitCode::from(2)
    })
}
