// SPDX-License-Identifier: AGPL-3.0-only
//! One `psyche run` whose memory reads a chosen date. The evaluation starts
//! itself again for each question, so the installed program needs no such flag.
use psys::{
    cli::{self, Command, Exit},
    config,
    live::App,
    program::{self, Failure},
    subscription,
};
use psys_types::At;
use std::{
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

pub const FLAG: &str = "--evaluation-at-ms";

fn start(args: &[String]) -> Result<Exit, Failure> {
    let usage = |cause: &str| Failure::new(Exit::Usage, cause);
    let (ms, run) = args
        .split_first()
        .ok_or_else(|| usage("name the evaluation time"))?;
    let at = ms.parse().map_err(|_| usage("invalid evaluation time"))?;
    let command =
        cli::parse(run.iter().cloned()).map_err(|cause| Failure::new(Exit::Usage, cause))?;
    if !matches!(command, Command::Run { .. }) {
        return Err(usage("only run takes an evaluation time"));
    }
    let wrong = |cause: String| Failure::new(Exit::Config, cause);
    subscription::check().map_err(wrong)?;
    config::gateway().map_err(|cause| wrong(cause.into()))?;
    config::check_calls().map_err(wrong)?;
    program::execute(
        &App::command().with_evaluation_time(At(at)),
        command,
        &std::env::current_dir()?,
        io::BufReader::new(io::stdin()),
        &mut io::stdout().lock(),
        &mut io::stderr(),
    )
}

/// Run what follows [`FLAG`] and end as `psyche` does.
pub fn run(args: &[String]) -> ExitCode {
    let ended = start(args);
    psys::database::release();
    if !psys_model::settle(Duration::from_secs(1)) {
        psys_model::settle(psys_model::SETTLES_WITHIN);
    }
    match ended {
        Ok(exit) => exit.into(),
        Err(Failure(exit, cause)) => {
            let _ = writeln!(io::stderr(), "memory-eval: {cause}");
            exit.into()
        }
    }
}
