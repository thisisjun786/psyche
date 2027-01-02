// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]

mod bundle;
mod maintenance;
mod release;
mod service;
mod update;

use psys::cli::{self, Command, Exit};
use psys::config;
use psys::program::{self, Backend as _, Failure};
use psys::subscription::Opening;
use std::io::{self, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::ExitCode;
use std::time::Duration;

/// Check the settings that every command with a model needs.
fn connected() -> Result<(), Failure> {
    let wrong = |cause: String| Failure::new(Exit::Config, cause);
    psys::subscription::check().map_err(wrong)?;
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

/// What these arguments say about the conversation they open.
/// Anything wrong with it is for the command itself to report.
fn opening(args: &[String]) -> Opening {
    let app = psys::live::App::command();
    let usual = || Some(config::home().ok()?.join("sessions"));
    let mut model = None;
    let format = match cli::parse(args.iter().cloned()) {
        Ok(Command::Resume { sessions, selector }) => sessions.or_else(usual).and_then(|dir| {
            let rows = app.list(&dir).ok()?;
            let id = psys::listing::resolve(&rows, selector.as_deref()).ok()?;
            app.format_of(&dir, id)
        }),
        Ok(
            Command::Chat { options, .. }
            | Command::Run { options, .. }
            | Command::Rpc { options, .. },
        ) => {
            model = options.model;
            let folder = options.sessions.or_else(usual);
            let place = options.session.zip(folder);
            place.and_then(|(session, folder)| app.format_of(&folder, &session))
        }
        _ => None,
    };
    Opening { format, model }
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
    if first.is_some_and(|first| offline.contains(&first)) {
        return Ok(());
    }
    let settings = psys::subscription::defaults(|| opening(args));
    if settings.is_empty() {
        return Ok(());
    }
    let failed = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .envs(settings)
        .exec();
    Err(failed.into())
}

/// Replace this process with the full screen, on a new conversation or on the
/// given one. Returns if the screen is not installed.
fn full_screen(app: &psys::live::App, session: Option<&str>) -> Result<(), Failure> {
    connected()?;
    // An earlier conversation brings its own model, and the screen tells why
    // one cannot open.
    if session.is_none() {
        app.ready(&std::env::current_dir()?)?;
    }
    let screen = std::env::current_exe()?.with_file_name("psyche-terminal");
    if !screen.is_file() {
        return Ok(());
    }
    let session = session.into_iter().flat_map(|id| ["--session", id]);
    Err(std::process::Command::new(screen)
        .args(session)
        .exec()
        .into())
}

/// The session that `resume` names in the usual directory.
fn chosen(app: &psys::live::App, selector: Option<&str>) -> Result<String, Failure> {
    let dir = config::home()
        .map_err(|cause| Failure::new(Exit::Config, cause))?
        .join("sessions");
    let rows = app.list(&dir)?;
    psys::listing::resolve(&rows, selector)
        .map(str::to_owned)
        .map_err(|cause| Failure::new(Exit::Session, cause))
}

fn start() -> Result<Exit, Failure> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| Failure::new(Exit::Usage, "arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(help) = cli::help(&args) {
        write!(io::stdout(), "{help}")?;
        return Ok(Exit::Success);
    }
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
    if args.first().is_some_and(|first| first == "guide") {
        return psys::guide::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "login") {
        return psys::subscription::login(&args);
    }
    if args.first().is_some_and(|first| first == "logout") {
        return psys::subscription::logout(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "accounts") {
        return psys::subscription::accounts(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "key") {
        return psys::key::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "hub") {
        return psys::hub::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "models") {
        return psys::models::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "feedback") {
        return psys::corpus::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "corpus") {
        return psys::corpus::command::execute(&args, &mut io::stdout().lock());
    }
    if args
        .first()
        .is_some_and(|first| first == "fleet" || first == "worker")
    {
        return psys::fleet::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "git") {
        return psys::git::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "originals") {
        return psys::originals::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "mail") {
        return psys::mail::execute(&args, &mut io::stdout().lock());
    }
    #[cfg(target_os = "linux")]
    if let [first, action, ..] = args.as_slice()
        && first == "t3"
        && psys::t3_worker::command::ACTIONS.contains(&action.as_str())
    {
        return psys::t3_worker::command::execute(&args, &mut io::stdout().lock());
    }
    with_sign_in(&args)?;
    if args.first().is_some_and(|first| first == "doctor") {
        return psys::doctor::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "scenario") {
        if !psys::scenarios::command::looks(&args) {
            connected()?;
        }
        return psys::scenarios::command::execute(&args, &mut io::stdout());
    }
    if args.first().is_some_and(|first| first == "world") {
        connected()?;
        return psys::live::world::execute(
            &args,
            &mut io::BufReader::new(io::stdin()),
            &mut io::stdout().lock(),
        );
    }
    if args.first().is_some_and(|first| first == "advise") {
        connected()?;
        let (mut input, mut out) = (io::stdin().lock(), io::stdout().lock());
        return psys::live::advise::execute(&args, &mut input, &mut out);
    }
    if args.first().is_some_and(|first| first == "directory") {
        return psys::directory::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "space") {
        if args.get(1).is_some_and(|second| second == "run") {
            connected()?;
        }
        return psys::live::space::execute(&args, &mut io::stdout().lock());
    }
    if args.first().is_some_and(|first| first == "telegram") {
        connected()?;
        return psys::telegram::execute(&args);
    }
    let app = psys::live::App::command();
    #[cfg(feature = "evaluation-clock")]
    let (app, args) = match args.as_slice() {
        [flag, ms, run, ..] if flag == "--evaluation-at-ms" && run == "run" => {
            let at = ms
                .parse()
                .map_err(|_| Failure::new(Exit::Usage, "invalid evaluation time"))?;
            (
                app.with_evaluation_time(psys_types::At(at)),
                args.into_iter().skip(2).collect(),
            )
        }
        _ => (app, args),
    };
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    if args.is_empty() && interactive {
        full_screen(&app, None)?;
    }
    let command = cli::parse(args).map_err(|message| Failure::new(Exit::Usage, message))?;
    // The full screen always uses the usual directory.
    if let Command::Resume {
        sessions: None,
        selector,
    } = &command
        && interactive
    {
        let session = chosen(&app, selector.as_deref())?;
        full_screen(&app, Some(&session))?;
    }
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
    if let Some(status) = psys_runtime::external::supervisor_entry() {
        return status;
    }
    #[cfg(target_os = "linux")]
    if let Some(status) = psys::t3_worker::entry() {
        return status;
    }
    let ended = start();
    psys::database::release();
    // An official client may still be saving its sign-in after a stop.
    if !psys_model::settle(Duration::from_secs(1)) {
        let _ = writeln!(io::stderr(), "psyche: saving a subscription sign-in");
        psys_model::settle(psys_model::SETTLES_WITHIN);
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
