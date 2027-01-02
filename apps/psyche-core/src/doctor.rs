// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche doctor`: points out models that background work cannot reach and
//! what has been left open for too long. It reads and never repairs, so running
//! it cannot settle or expire anything.
use crate::{
    cli::Exit,
    config,
    pieria::{Product, questions},
    program::Failure,
    seat,
};
use psys_kit::exclusions::Exclusions;
use std::{io::Write, path::PathBuf, sync::Arc};

mod routes;

const USAGE: &str = "expected psyche doctor, with --sessions DIR";

fn parse(args: &[String]) -> Result<Option<PathBuf>, &'static str> {
    match args {
        [_] => Ok(None),
        [_, flag, dir] if flag == "--sessions" && !dir.trim().is_empty() => Ok(Some(dir.into())),
        _ => Err(USAGE),
    }
}

/// # Errors
/// Returns the reason the decisions cannot be read. A finding is no error.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let dir = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let dir = match dir {
        Some(dir) => dir,
        None => config::home()
            .map_err(|e| Failure::new(Exit::Config, e))?
            .join("sessions"),
    };
    // It calls no model, so it works without a gateway.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    for warning in rt.block_on(routes::warnings()) {
        writeln!(out, "warning: {warning}")?;
    }
    // Opening engine storage would create it.
    if !seat::connected(&dir) && !dir.join("engines.json").exists() {
        writeln!(out, "No open decisions.")?;
        return Ok(Exit::Success);
    }
    let owner = Product::load()?.owner;
    // The tools and the session name the same resolved folder.
    let folder = std::env::current_dir()?
        .canonicalize()?
        .into_os_string()
        .into_string()
        .map_err(|_| Failure::new(Exit::Config, "working directory must be UTF-8"))?;
    let setting = std::env::var_os(crate::database::SETTING);
    let selected = rt.block_on(seat::select_for_chat(
        &dir,
        setting.as_deref(),
        &mut Vec::new(),
    ))?;
    let failed = |cause| Failure::new(Exit::Session, cause);
    let exclusions = Exclusions::open_with_log(&dir, &owner, selected.policy).map_err(failed)?;
    let behind = selected.corpus.as_ref();
    let behind =
        behind.map(|place| rt.block_on(crate::corpus::overdue(place, &selected.db, &dir, &owner)));
    let questions = questions::open(Arc::clone(&selected.seat), owner, &folder, exclusions);
    let found = rt.block_on(questions.overdue()).map_err(failed)?;
    for (decision, days, text) in &found.here {
        let text = text.as_deref().unwrap_or("(its words are excluded)");
        writeln!(
            out,
            "warning: undecided for {days} days: [{}] {}",
            decision.escape_debug(),
            text.escape_debug()
        )?;
    }
    if !found.here.is_empty() {
        writeln!(
            out,
            "Settle one in chat with /decide ID confirm or discard. It lapses after 365 days unless you use pin."
        )?;
    }
    if found.elsewhere > 0 {
        writeln!(
            out,
            "warning: {} more in other folders. Run psyche doctor there to see them.",
            found.elsewhere
        )?;
    }
    if found.here.is_empty() && found.elsewhere == 0 {
        writeln!(out, "No decision has been open for too long.")?;
    }
    if let Some(behind) = behind.flatten() {
        writeln!(out, "warning: {behind}.")?;
    }
    Ok(Exit::Success)
}

#[test]
fn doctor_takes_a_sessions_folder_and_nothing_else() {
    let args = |words: &[&str]| words.iter().map(|w| (*w).into()).collect::<Vec<String>>();
    assert_eq!(parse(&args(&["doctor"])), Ok(None));
    let dir = parse(&args(&["doctor", "--sessions", "/s"]));
    assert_eq!(dir, Ok(Some("/s".into())));
    for words in [&["doctor", "x"][..], &["doctor", "--sessions", " "]] {
        assert_eq!(parse(&args(words)), Err(USAGE));
    }
}
