// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![forbid(unsafe_code)]

mod maintenance;
mod release;
mod service;
mod update;

use psyche_core::cli::{self, Command, Exit};
use psyche_core::config;
use psyche_core::program::{self, Failure};
use std::io::{self, Write};
use std::process::ExitCode;

fn start() -> Result<Exit, Failure> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| Failure::new(Exit::Usage, "arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if matches!(
        args.first().map(String::as_str),
        Some("backup" | "verify" | "restore" | "update" | "rollback")
    ) {
        return maintenance::execute(&args);
    }
    if args
        .first()
        .is_some_and(|first| service::COMMANDS.contains(&first.as_str()))
    {
        return service::execute(&args);
    }
    let command = cli::parse(args).map_err(|message| Failure::new(Exit::Usage, message))?;
    if matches!(
        command,
        Command::Chat { .. } | Command::Run { .. } | Command::Resume { .. } | Command::Rpc { .. }
    ) && !matches!(&command, Command::Run { input, .. } if program::local_forget(input).is_some())
    {
        config::gateway().map_err(|message| Failure::new(Exit::Config, message))?;
    }
    program::execute(
        &psyche_core::live::App::command(),
        command,
        &std::env::current_dir()?,
        io::BufReader::new(io::stdin()),
        &mut io::stdout().lock(),
        &mut io::stderr(),
    )
}

fn main() -> ExitCode {
    match start() {
        Ok(exit) => exit.into(),
        Err(Failure(exit, cause)) => {
            if writeln!(io::stderr().lock(), "psyche: {cause}").is_err() {
                return Exit::Failed.into();
            }
            exit.into()
        }
    }
}
