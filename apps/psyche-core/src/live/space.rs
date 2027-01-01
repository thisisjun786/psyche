// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche space`: read what a declared space noted or advised, and withdraw a question or an
//! original from it.
use crate::{cli::Exit, config, declared, pieria::Product, program::Failure};
use psys_kit::seat::CoreSeat;
use psys_outlets::{Owner, commit::Record};
use psys_world::space::{self as world, board::Reader};
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf, sync::Arc};

const USAGE: &str = "expected space ID [--sessions DIR] or space forget ID MATTER [--sessions DIR]";

#[derive(Debug, PartialEq, Eq)]
struct Request {
    space: String,
    /// The question to withdraw, by the name its records carry, or the original, by its address.
    forget: Option<String>,
    sessions: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Request, &'static str> {
    let (mut words, mut sessions) = (vec![], None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                let dir = args.next().filter(|dir| !dir.trim().is_empty());
                sessions = Some(PathBuf::from(dir.ok_or(USAGE)?));
            }
            flag if flag.starts_with('-') => return Err(USAGE),
            word => words.push(word),
        }
    }
    let (space, forget) = match words.as_slice() {
        ["forget", space, matter] => (space, Some((*matter).into())),
        [space] => (space, None),
        _ => return Err(USAGE),
    };
    Ok(Request {
        space: (*space).into(),
        forget,
        sessions,
    })
}

fn line(record: &Record) -> Value {
    let body: Value = serde_json::from_str(&record.proposal.body.0).unwrap_or_default();
    json!({"seq":record.seq,"at":record.proposal.at.0,"kind":record.proposal.kind,"body":body})
}

/// Withdraws every original at this address with all of its versions, and so whatever was taken
/// from them: what is on the board, in the memory and in the news. Says how many there were.
async fn forget_original(
    seat: &Arc<dyn CoreSeat>,
    space: &str,
    owner: &Owner,
    matter: &str,
) -> Result<usize, Failure> {
    let unread = |_| Failure::new(Exit::Session, "engine storage unavailable");
    // Only a real space has a board. Anything else is asked about its questions.
    let known = declared::is_real(seat.as_ref(), owner).await;
    if !known.map_err(|_| Failure::new(Exit::Session, "engine storage unavailable"))? {
        return Ok(0);
    }
    let real = world::Space::new(space, world::Reality::Real, world::Protocol::Observe);
    let real = real.map_err(|e| Failure::new(Exit::Usage, e.0))?;
    let board = Reader::new(real, owner.clone(), seat.clone());
    let pinned = board.pinned().await.map_err(unread)?;
    let known = board.known().await.map_err(unread)?;
    let named = pinned.iter().filter(|one| one.address == matter);
    let mut ids: std::collections::BTreeSet<_> = named.map(|one| one.id.clone()).collect();
    ids.extend(known.into_iter().filter(|id| id == matter));
    for id in &ids {
        // The original comes first. A conversation that opens later finishes what is cut off.
        for source in board.sources(id).await.map_err(unread)? {
            let gone = seat.withdraw_source(&source.id).await;
            gone.map_err(|_| Failure::new(Exit::Session, "the withdrawal was not confirmed"))?;
        }
    }
    Ok(ids.len())
}

/// # Errors
/// Returns the reason the records cannot be read or changed.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let request = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    if request.space == declared::VILLAGE {
        return Err(Failure::new(
            Exit::Usage,
            "the village has commands of its own, see psyche world",
        ));
    }
    let product = Product::load()?;
    let owner = declared::owner(&request.space, &product.owner)?;
    let engine = format!("{}{}", psys_outlets::stream::SPACE, request.space);
    let dir = match request.sessions {
        Some(dir) => dir,
        None => {
            let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let database = std::env::var_os(crate::database::SETTING);
    let mut hidden = vec![];
    rt.block_on(async {
        let seat = crate::seat::select(&dir, database.as_deref(), &mut hidden).await?;
        if let Some(matter) = &request.forget {
            let originals = forget_original(&seat, &request.space, &owner, matter).await?;
            if originals > 0 {
                let gone = json!({"matter":matter,"originals":originals,"withdrawn":true});
                writeln!(out, "{gone}")?;
                return Ok(Exit::Success);
            }
            if !super::advise::asked(seat.as_ref(), &engine, &owner, matter).await? {
                let why = "no such question or original in this space. Use the matter or the address \
                           that its records name";
                return Err(Failure::new(Exit::Usage, why));
            }
            let source = declared::question::source(&engine, &product.owner, matter, "question");
            let gone = seat.withdraw_source(&source).await;
            gone.map_err(|_| Failure::new(Exit::Session, "the withdrawal was not confirmed"))?;
            writeln!(out, "{}", json!({"matter":matter,"withdrawn":true}))?;
            return Ok(Exit::Success);
        }
        let mut after = 0;
        loop {
            let page = seat.read(&engine, &owner, after, 1024).await;
            let page =
                page.map_err(|_| Failure::new(Exit::Session, "engine storage unavailable"))?;
            let Some(end) = page.last().map(|record| record.seq) else {
                return Ok(Exit::Success);
            };
            after = end;
            for record in &page {
                writeln!(out, "{}", line(record))?;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_names_a_space_or_a_question_to_withdraw() {
        let words = |words: &str| {
            let words: Vec<_> = words.split(' ').map(String::from).collect();
            parse(&words)
        };
        let show = words("space desk --sessions here").unwrap();
        assert_eq!((show.space.as_str(), show.forget), ("desk", None));
        assert_eq!(show.sessions, Some("here".into()));
        let forget = words("space forget desk move-1a2b3c4d").unwrap();
        assert_eq!(forget.forget, Some("move-1a2b3c4d".into()));
        for wrong in [
            "space",
            "space a b",
            "space forget desk",
            "space desk --all",
        ] {
            assert!(words(wrong).is_err(), "{wrong}");
        }
    }
}
