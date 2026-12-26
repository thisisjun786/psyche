// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![forbid(unsafe_code)]

use psyche_icarus::cli::{self, Command, Exit};
use psyche_icarus::config;
use psyche_icarus::program::Failure;
use std::io::{self, Write};
use std::process::ExitCode;

fn start() -> Result<Exit, Failure> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| Failure(Exit::Usage, "arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let command = cli::parse(args).map_err(|message| Failure(Exit::Usage, message))?;
    match command {
        Command::Help => io::stdout().lock().write_all(cli::HELP.as_bytes())?,
        Command::Version => io::stdout().lock().write_all(cli::VERSION.as_bytes())?,
        Command::Sessions { .. } | Command::Cache { .. } | Command::Fork { .. } => {
            return Err(Failure(
                Exit::Failed,
                "the session index is not linked in this build",
            ));
        }
        Command::Chat { .. }
        | Command::Run { .. }
        | Command::Resume { .. }
        | Command::Rpc { .. } => {
            config::gateway().map_err(|message| Failure(Exit::Config, message))?;
            return Err(Failure(
                Exit::Failed,
                "the live runtime is not linked in this build",
            ));
        }
    }
    Ok(Exit::Success)
}

fn main() -> ExitCode {
    match start() {
        Ok(exit) => exit.into(),
        Err(Failure(exit, cause)) => {
            if writeln!(io::stderr().lock(), "icarus: {cause}").is_err() {
                return Exit::Failed.into();
            }
            exit.into()
        }
    }
}
