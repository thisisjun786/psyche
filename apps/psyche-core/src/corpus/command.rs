// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche corpus`: what the owner does with the collection. No agent has a way
//! to any of this.
use super::{originals::Folder, recall::LOCAL};
use crate::{
    cli::Exit,
    live::Wall,
    pieria::Product,
    program::{Backend as _, Failure},
    seat,
};
use psys_corpus::{
    Fault, Store as _,
    dataset::{Format, Split, ranking},
    export::{Criteria, Originals},
    journal::episode_id,
    replay::Rerun,
};
use psys_corpus_pg::{Archive, Gone, PgCorpus};
use psys_model::Clock as _;
use psys_outlets::{Cancel, Rerank, corpus::Module};
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
};

pub const HELP: &str = "\
Take out, delete or run again what was collected for training. It needs the
conversations to be in PostgreSQL.

  psyche corpus export FORMAT DIR [--name NAME] [--route NAME]... [--sessions DIR]
      Write train and holdout files into DIR. FORMAT is atif, sft, dpo or
      reranker. Answers of providers that let no other model learn from them stay
      out, and so does all that was deleted. --route takes only the connections
      that it names. The database keeps the counts, the criteria and the SHA-256
      of each file under NAME and its next version.

  psyche corpus replay [--name NAME] [--limit N] [--sessions DIR]
      Let the reranking model of this computer order again what recall ordered in
      the last N conversations, 5 unless told otherwise. It asks nobody outside
      and changes no memory. What comes out is collected as a replay.

  psyche corpus forget SESSION [--sessions DIR]
  psyche corpus forget --all [--sessions DIR]
      Delete what was collected about a conversation with its tasks and replays,
      or about this agent. A conversation that still exists is collected again,
      so delete it first or set PSYCHE_CORPUS=off.
";

const USAGE: &str = "expected psyche corpus export, replay or forget. See psyche corpus --help";

#[derive(Debug, PartialEq, Eq)]
enum Act {
    Export {
        format: Format,
        out: PathBuf,
        name: Option<String>,
        routes: BTreeSet<String>,
    },
    Replay {
        name: Option<String>,
        limit: usize,
    },
    /// `None` means everything of this agent.
    Forget(Option<String>),
}

fn parse(args: &[String]) -> Result<(Act, Option<PathBuf>), &'static str> {
    let mut args = args.iter().skip(1);
    let act = args.next().ok_or(USAGE)?;
    let (mut plain, mut name, mut sessions) = (Vec::new(), None, None);
    let (mut routes, mut limit, mut all) = (BTreeSet::new(), None, false);
    while let Some(arg) = args.next() {
        let mut value = || {
            let value = args.next().filter(|value| !value.trim().is_empty());
            value.cloned().ok_or(USAGE)
        };
        match (arg.as_str(), act.as_str()) {
            ("--sessions", _) => sessions = Some(PathBuf::from(value()?)),
            ("--name", "export" | "replay") => name = Some(value()?),
            ("--route", "export") => _ = routes.insert(value()?),
            ("--limit", "replay") => {
                let count = value()?.parse().ok().filter(|count| *count > 0);
                limit = Some(count.ok_or(USAGE)?);
            }
            ("--all", "forget") => all = true,
            (flag, _) if flag.starts_with("--") => return Err(USAGE),
            _ => plain.push(arg.clone()),
        }
    }
    let act = match (act.as_str(), plain.as_slice()) {
        ("export", [format, out]) => Act::Export {
            format: format_of(format).ok_or(USAGE)?,
            out: out.into(),
            name,
            routes,
        },
        ("replay", []) => Act::Replay {
            name,
            limit: limit.unwrap_or(5),
        },
        ("forget", []) if all => Act::Forget(None),
        ("forget", [session]) if !all => Act::Forget(Some(session.clone())),
        _ => return Err(USAGE),
    };
    Ok((act, sessions))
}

fn format_of(name: &str) -> Option<Format> {
    Some(match name {
        "atif" => Format::Atif,
        "sft" => Format::Sft,
        "dpo" => Format::Dpo,
        "reranker" => Format::Reranker,
        _ => return None,
    })
}

fn failed(fault: Fault) -> Failure {
    let (Fault::Unavailable(why) | Fault::Refused(why)) = fault;
    Failure::new(Exit::Session, why)
}

/// # Errors
/// Returns the reason why nothing was done.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let (act, sessions) = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let product = Product::load()?;
    let dir = super::folder(sessions)?;
    // Nothing is opened for a replay that has no model to run.
    let model = match &act {
        Act::Replay { .. } => Some(crate::models::reranker()?),
        _ => None,
    };
    super::runtime()?.block_on(async {
        let setting = std::env::var_os(crate::database::SETTING);
        let selected = seat::select_for_chat(&dir, setting.as_deref(), &mut Vec::new()).await?;
        let Some(place) = selected.place.clone() else {
            let why = format!(
                "nothing is collected without PostgreSQL. Set {}=managed",
                crate::database::SETTING
            );
            return Err(Failure::new(Exit::Config, why));
        };
        let mut archive = Archive::open(&place.config).await.map_err(failed)?;
        let words = Folder {
            dir: dir.clone(),
            seat: place.seat.clone(),
            sessions: selected.db.clone(),
            ledger: selected.seat.clone(),
            open: Default::default(),
        };
        match act {
            Act::Export {
                format,
                out: folder,
                name,
                routes,
            } => {
                let criteria = Criteria {
                    routes: (!routes.is_empty()).then_some(routes),
                    ..format.criteria()
                };
                let name = name.unwrap_or_else(|| format.name().into());
                export(&mut archive, &words, (format, &name), &criteria, &folder, out).await
            }
            Act::Replay { name, limit } => {
                let model = model.expect("opened above");
                let store = PgCorpus::new(place.config.clone());
                let name = name.unwrap_or_else(|| model.name().into());
                let done = replay(&mut archive, &store, &words, (&name, limit), &*model).await?;
                writeln!(
                    out,
                    "Ordered {} lists of {} conversations again with {}. The same memory came first in {}.",
                    done.rankings,
                    done.episodes,
                    model.name(),
                    done.same
                )?;
                Ok(())
            }
            Act::Forget(session) => {
                let gone = match &session {
                    None => archive.forget_owner(&product.owner).await,
                    Some(name) => {
                        let app = crate::live::App::command();
                        let rows = app.list(&dir)?;
                        // One that was deleted is in no list and has its name still.
                        let id = crate::listing::resolve(&rows, Some(name)).unwrap_or(name);
                        let key = crate::index::session(&product.owner, id);
                        archive.forget_root(&episode_id(&place.seat, &key)).await
                    }
                };
                let Gone {
                    episodes,
                    steps,
                    signals,
                } = gone.map_err(failed)?;
                writeln!(
                    out,
                    "Deleted {episodes} episodes with {steps} steps and {signals} reactions. The conversations themselves were not touched."
                )?;
                Ok(())
            }
        }
    })?;
    Ok(Exit::Success)
}

async fn export(
    archive: &mut Archive,
    words: &dyn Originals,
    (format, name): (Format, &str),
    criteria: &Criteria,
    folder: &Path,
    out: &mut impl Write,
) -> Result<(), Failure> {
    std::fs::create_dir_all(folder)?;
    let taken = Split::ALL.map(|split| folder.join(format.file_name(split)));
    if let Some(path) = taken.iter().find(|path| path.exists()) {
        let why = format!("{} is there already. Choose another folder", path.display());
        return Err(Failure::new(Exit::Usage, why));
    }
    let bundle = archive.bundle(name, format, criteria, words).await;
    let (dataset, files) = bundle.map_err(failed)?;
    files.save(folder)?;
    for (split, path) in Split::ALL.iter().zip(&taken) {
        let file = files.file(*split);
        writeln!(
            out,
            "{}  {} examples  sha256 {}",
            path.display(),
            file.records,
            file.sha256()
        )?;
    }
    writeln!(
        out,
        "{} version {} has {} steps of {} episodes.",
        dataset.name, dataset.version, dataset.steps, dataset.episodes
    )?;
    let fronts = &dataset.contents["fronts"];
    writeln!(
        out,
        "{} requests are the ones in their receipts. {} could not be compared.",
        fronts["checked"], fronts["unchecked"]
    )?;
    let left_out = dataset.left_out.as_object().into_iter().flatten();
    let left_out: Vec<_> = left_out.map(|(why, n)| format!("{n} {why}")).collect();
    if !left_out.is_empty() {
        writeln!(out, "Left out: {} steps.", left_out.join(", "))?;
    }
    Ok(())
}

/// What a replay did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Replayed {
    pub episodes: usize,
    pub rankings: usize,
    /// How often the best document stayed the best.
    pub same: usize,
}

/// Run `model` over the last `limit` episodes with a ranking, and collect what
/// it answers under `name`.
///
/// # Errors
/// If the database or the model stops answering. What was done until then is
/// collected, and the same name goes on from there.
pub async fn replay(
    archive: &mut Archive,
    store: &PgCorpus,
    words: &dyn Originals,
    (name, limit): (&str, usize),
    model: &dyn Rerank,
) -> Result<Replayed, Failure> {
    let criteria = Criteria {
        modules: [Module::Rhea].into(),
        ..Criteria::default()
    };
    let export = archive.export(&criteria, words).await.map_err(failed)?;
    let ranked = export.examples.iter().rev();
    let ranked = ranked.filter(|one| one.steps.iter().any(|told| ranking(told).is_some()));
    let run = Rerun {
        name,
        model,
        route: LOCAL,
        now: Wall.now(),
    };
    let mut done = Replayed::default();
    for example in ranked.take(limit) {
        let batch = run.rank(example, &Cancel::default()).await;
        let batch = batch.map_err(|why| Failure::new(Exit::Failed, why.0))?;
        if batch.observations.is_empty() {
            continue;
        }
        store.keep(&batch).await.map_err(failed)?;
        done.episodes += 1;
        done.rankings += batch.signals.len();
        let same = |signal: &&psys_outlets::corpus::Signal| {
            signal.reaction == psys_outlets::corpus::Reaction::Verified
        };
        done.same += batch.signals.iter().filter(same).count();
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_says_what_to_take_out_run_or_delete() {
        let args = |line: &str| -> Vec<String> { line.split(' ').map(Into::into).collect() };
        let parsed = parse(&args("corpus export sft out --route a --route b --name n"));
        let export = Act::Export {
            format: Format::Sft,
            out: "out".into(),
            name: Some("n".into()),
            routes: ["a".into(), "b".into()].into(),
        };
        assert_eq!(parsed, Ok((export, None)));
        let replay = Act::Replay {
            name: None,
            limit: 3,
        };
        let parsed = parse(&args("corpus replay --limit 3 --sessions s"));
        assert_eq!(parsed, Ok((replay, Some("s".into()))));
        let all = parse(&args("corpus forget --all"));
        assert_eq!(all, Ok((Act::Forget(None), None)));
        // Nothing is deleted on a guess.
        for wrong in [
            "corpus",
            "corpus forget",
            "corpus forget talk --all",
            "corpus forget talk other",
            "corpus export sft",
            "corpus export csv out",
            "corpus replay --limit 0",
            "corpus replay --route a",
            "corpus forget talk --name x",
        ] {
            assert_eq!(parse(&args(wrong)), Err(USAGE), "{wrong}");
        }
    }
}
