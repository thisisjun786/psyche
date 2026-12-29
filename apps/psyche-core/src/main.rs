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
use std::io::{self, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::ExitCode;
use std::time::Duration;

/// Check the settings that every command with a model needs.
fn connected() -> Result<(), Failure> {
    let wrong = |cause: String| Failure::new(Exit::Config, cause);
    config::gateway().map_err(|cause| {
        let unset = ["PSYCHE_GATEWAY", "ICARUS_BASE_URL"]
            .iter()
            .all(|name| std::env::var_os(name).is_none());
        wrong(if unset {
            format!(
                "{cause}. Sign in with psyche login chatgpt or psyche login claude, then run psyche again"
            )
        } else {
            cause.into()
        })
    })?;
    config::check_calls().map_err(wrong)
}

/// Start this program again with the settings of a sign-in found on this
/// computer. Every part reads its settings from the environment.
fn with_sign_in(args: &[String]) -> Result<(), Failure> {
    let first = args.first().map(String::as_str);
    let offline = [
        "sessions",
        "fork",
        "cache",
        "-h",
        "--help",
        "-V",
        "--version",
    ];
    let settings = psyche_core::subscription::defaults();
    if settings.is_empty() || first.is_some_and(|first| offline.contains(&first)) {
        return Ok(());
    }
    let failed = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .envs(settings)
        .exec();
    Err(failed.into())
}

/// `psyche` alone in a terminal opens the full screen on this folder's last
/// conversation. Returns the arguments of a plain chat if the screen is not
/// installed.
fn open_folder(app: &psyche_core::live::App) -> Result<Vec<String>, Failure> {
    let session: Vec<_> = app
        .continues(&std::env::current_dir()?)?
        .into_iter()
        .flat_map(|id| ["--session".to_owned(), id])
        .collect();
    let screen = std::env::current_exe()?.with_file_name("psyche-terminal");
    if screen.is_file() {
        return Err(std::process::Command::new(screen)
            .args(session)
            .exec()
            .into());
    }
    Ok(["chat".to_owned()].into_iter().chain(session).collect())
}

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
    with_sign_in(&args)?;
    if args.first().is_some_and(|first| first == "world") {
        connected()?;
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
    let args = if args.is_empty() && io::stdin().is_terminal() && io::stdout().is_terminal() {
        connected()?;
        open_folder(&app)?
    } else {
        args
    };
    let command = cli::parse(args).map_err(|message| Failure::new(Exit::Usage, message))?;
    if matches!(
        command,
        Command::Chat { .. } | Command::Run { .. } | Command::Resume { .. } | Command::Rpc { .. }
    ) && !matches!(&command, Command::Run { input, .. } if program::local_forget(input).is_some())
    {
        connected()?;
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
