// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche scenario`: see the scenarios, start one and run what is due, for a computer on which
//! no conversation stays open. They are made and agreed to in a conversation.
use super::{Here, Scenarios, failed};
use crate::{cli::Exit, connections::Connections, pieria::Product, program::Failure};
use psys_outlets::BoxFuture;
use std::{
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

const USAGE: &str = "expected scenario list, start ID, start --run RUN, due or watch, each with an optional --sessions DIR";

enum Asked {
    List,
    Start(String),
    Again(String),
    Due,
    Watch,
}

fn parse(args: &[String]) -> Option<(Asked, Option<PathBuf>)> {
    let mut words: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let mut sessions = None;
    if let Some(at) = words.iter().position(|word| *word == "--sessions") {
        sessions = Some(PathBuf::from(*words.get(at + 1)?));
        words.drain(at..at + 2);
    }
    let asked = match *words {
        [] | ["list"] => Asked::List,
        ["start", "--run", run] => Asked::Again(run.into()),
        ["start", id] if !id.starts_with('-') => Asked::Start(id.into()),
        ["due"] => Asked::Due,
        ["watch"] => Asked::Watch,
        _ => return None,
    };
    Some((asked, sessions))
}

/// Whether this only looks, and needs no model.
#[must_use]
pub fn looks(args: &[String]) -> bool {
    !matches!(
        parse(args),
        Some((
            Asked::Start(_) | Asked::Again(_) | Asked::Due | Asked::Watch,
            _
        ))
    )
}

/// # Errors
/// The arguments are wrong, the scenarios cannot be read, or the one asked for does not start.
pub fn execute(args: &[String], out: &mut (impl Write + Send)) -> Result<Exit, Failure> {
    let (asked, sessions) = parse(args).ok_or_else(|| Failure::new(Exit::Usage, USAGE))?;
    let product = Product::load()?;
    let connected = Connections::load()?;
    let sessions = match sessions {
        Some(dir) => dir,
        None => {
            let home = crate::config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let scenarios = Scenarios::open(&Here {
        product: &product,
        connected: &connected,
        approvals: product.approvals_for(&[]),
        sessions: &sessions,
        folder: std::env::current_dir()?,
        model: Default::default(),
    })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let wrong = |cause: String| Failure::new(Exit::Failed, cause);
    let once = |scenarios: &Scenarios, out: &mut dyn Write| -> Result<(), Failure> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = lines.clone();
        let tell = move |_, text| -> BoxFuture<'static, ()> {
            kept.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text);
            Box::pin(async {})
        };
        rt.block_on(scenarios.due(&tell)).map_err(wrong)?;
        for line in lines.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            writeln!(out, "{line}")?;
        }
        Ok(out.flush()?)
    };
    match asked {
        Asked::List => {
            let all = rt.block_on(scenarios.all()).map_err(wrong)?;
            for one in all["scenarios"].as_array().into_iter().flatten() {
                writeln!(out, "{one}")?;
            }
        }
        Asked::Start(id) => {
            let run = rt.block_on(scenarios.start(&id)).map_err(wrong)?;
            writeln!(out, "{run}")?;
        }
        Asked::Again(run) => {
            let run = rt.block_on(scenarios.go_on(&run, None)).map_err(wrong)?;
            writeln!(out, "{run}")?;
        }
        Asked::Due => once(&scenarios, out)?,
        Asked::Watch => loop {
            if let Err(Failure(_, cause)) = once(&scenarios, out) {
                eprintln!("psyche: {}", failed(cause));
            }
            std::thread::sleep(super::LOOK);
        },
    }
    Ok(Exit::Success)
}
