// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `psys` starts the `psyche` installed beside it, so an update or a rollback
//! replaces one program whichever name a person typed.
#![forbid(unsafe_code)]

use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let error = match std::env::current_exe() {
        Ok(this) => Command::new(this.with_file_name("psyche"))
            .args(std::env::args_os().skip(1))
            .exec(),
        Err(error) => error,
    };
    eprintln!("psys: cannot start the psyche program beside it: {error}");
    ExitCode::FAILURE
}
