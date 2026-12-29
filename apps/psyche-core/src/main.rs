// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![forbid(unsafe_code)]

mod bundle;
mod maintenance;
mod release;
mod service;
mod update;

use psyche_core::cli::{self, Command, Exit};
use psyche_core::config;
use psyche_core::program::{self, Failure};
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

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
    if args.first().is_some_and(|first| first == "login") {
        return psyche_core::subscription::login(&args);
    }
    if args == ["accounts"] {
        return psyche_core::subscription::accounts(&mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "key") {
        return psyche_core::key::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "models") {
        return psyche_core::models::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "doctor") {
        return psyche_core::doctor::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "world") {
        config::gateway().map_err(|message| Failure::new(Exit::Config, message))?;
        config::check_calls().map_err(|message| Failure::new(Exit::Config, message))?;
        return psyche_core::live::world::execute(
            &args,
            &mut io::BufReader::new(io::stdin()),
            &mut io::stdout().lock(),
        );
    }
    let app = psyche_core::live::App::command();
    #[cfg(feature = "evaluation-clock")]
    let (app, args) = match args.as_slice() {
        [flag, ms, run, ..] if flag == "--evaluation-at-ms" && run == "run" => {
            let at = ms
                .parse()
                .map_err(|_| Failure::new(Exit::Usage, "invalid evaluation time"))?;
            (
                app.with_evaluation_time(psyche_types::At(at)),
                args.into_iter().skip(2).collect(),
            )
        }
        _ => (app, args),
    };
    let command = cli::parse(args).map_err(|message| Failure::new(Exit::Usage, message))?;
    if matches!(
        command,
        Command::Chat { .. } | Command::Run { .. } | Command::Resume { .. } | Command::Rpc { .. }
    ) && !matches!(&command, Command::Run { input, .. } if program::local_forget(input).is_some())
    {
        config::gateway().map_err(|message| Failure::new(Exit::Config, message))?;
        config::check_calls().map_err(|message| Failure::new(Exit::Config, message))?;
    }
    program::execute(
        &app,
        command,
        &std::env::current_dir()?,
        io::BufReader::new(io::stdin()),
        &mut io::stdout().lock(),
        &mut io::stderr(),
    )
}

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if let Some(status) = psyche_runtime::external::supervisor_entry() {
        return status;
    }
    let ended = start();
    // An official client may still be saving its sign-in after a stop.
    if !psyche_model::settle(Duration::from_secs(1)) {
        let _ = writeln!(io::stderr(), "psyche: saving a subscription sign-in");
        psyche_model::settle(psyche_model::SETTLES_WITHIN);
    }
    match ended {
        Ok(exit) => exit.into(),
        Err(Failure(exit, cause)) => {
            if writeln!(io::stderr().lock(), "psyche: {cause}").is_err() {
                return Exit::Failed.into();
            }
            exit.into()
        }
    }
}
