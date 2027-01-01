// SPDX-License-Identifier: AGPL-3.0-only
//! Which accounts are one person, team or organization. The model looks them
//! up and proposes links with a tool. Only `psyche directory` confirms one.
use crate::{cli::Exit, config, live::Wall, pieria::Product, program::Failure};
use psys_cognition::mind::{
    directory::{self as book, Directory, Entry, Error, Kind, Link, Pending},
    engine::NAME as MEMORY,
};
use psys_kit::{hands::DIRECTORY, seat::CoreSeat};
use psys_model::Clock;
use psys_session_journal::tools::Tools;
use psys_types::{ActResult, At, Json, Owner, SourceRef, Tool, Unsure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    io::Write,
    path::PathBuf,
    sync::Arc,
};

const USAGE: &str = "expected directory [list], directory confirm N, directory decline N, \
    directory add KIND NAME [ACCOUNT...] or directory split N NAME ACCOUNT..., each with an \
    optional --sessions DIR";
/// Entries in one answer of the tool.
const SHOWN: usize = 20;
/// What can rest on a link.
const ENGINES: [&str; 3] = [MEMORY, "pieria", "completion"];

fn now() -> At {
    Wall.now()
}

fn shown(entry: &Entry) -> Value {
    json!({"entry":entry.id,"kind":entry.kind,"name":entry.name,
        "accounts":entry.accounts,"member_of":entry.member_of})
}

fn waiting(Pending { id, link }: &Pending) -> Value {
    json!({"proposal":id,"link":link})
}

pub(crate) fn tool() -> Tool {
    let words = |about: &str| json!({"type":"string","maxLength":book::TEXT,"description":about});
    let accounts = json!({"type":"array","items":words("Service and ID as the source spells them, such as slack:U123 or mail:ada@example.com.")});
    let id = json!({"type":"integer","minimum":1});
    Tool {
        name: DIRECTORY.into(),
        about: "Look up which accounts belong to one person, team or organization with find. \
            Propose a link with propose when there is evidence that accounts are the same one. \
            Same names alone are none. A proposal changes nothing: the person confirms it with \
            psyche directory confirm N, so tell them its number and why."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"properties":{
                "find":words("Part of a name or account. Empty for all."),
                "propose":{"type":"object","additionalProperties":false,"required":["why"],"properties":{
                    "entry":id,"kind":{"type":"string","enum":["person","team","organization","other"]},
                    "name":words("For a new entry, with kind. Leave out entry."),"accounts":accounts,
                    "member_of":{"type":"array","items":id},"why":words("The evidence, for the person to judge.")}}
            }})
            .to_string(),
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    #[serde(default)]
    find: Option<String>,
    #[serde(default)]
    propose: Option<Link>,
}

/// Serve [`tool`] beside the session's other tools.
pub(crate) fn wrap(tools: Arc<dyn Tools>, seat: Arc<dyn CoreSeat>, owner: Owner) -> Arc<dyn Tools> {
    psys_kit::actions::answered_later(tools, DIRECTORY, move |call| {
        let (seat, owner) = (seat.clone(), owner.clone());
        let args = serde_json::from_str::<Arguments>(&call.args);
        Box::pin(async move {
            match args {
                Ok(args) => answer(seat, owner, args)
                    .await
                    .unwrap_or_else(|error| ActResult::Failed(why(error))),
                Err(error) => ActResult::Failed(format!("invalid {DIRECTORY} arguments: {error}")),
            }
        })
    })
}

fn why(error: Error) -> String {
    match error {
        Error::Refused(why) => format!("{why}."),
        Error::Store(_) => "The directory cannot be read or changed now.".into(),
    }
}

async fn answer(
    seat: Arc<dyn CoreSeat>,
    owner: Owner,
    args: Arguments,
) -> Result<ActResult, Error> {
    let directory = Directory::new(seat.clone(), owner);
    let text = match args {
        Arguments {
            find: None,
            propose: Some(link),
        } => {
            seat.start(book::NAME).await?;
            let id = directory.propose(&link, now()).await?;
            format!(
                "Proposal {id} waits for the person. Nothing is linked before they run: psyche directory confirm {id}"
            )
        }
        Arguments {
            find: Some(words),
            propose: None,
        } => {
            let book = directory.book().await?;
            let found: Vec<_> = book.find(&words).collect();
            let entries: Vec<_> = found.iter().take(SHOWN).map(|e| shown(e)).collect();
            let waits: Vec<_> = book.pending.iter().take(SHOWN).map(waiting).collect();
            let text =
                json!({"entries":entries,"found":found.len(),"waiting_for_the_person":waits});
            // A split finds what was concluded from this answer by these records.
            let from = found.iter().take(SHOWN).flat_map(|e| book.basis(e));
            return Ok(ActResult::Quoted {
                text: text.to_string(),
                from: from.collect(),
                files: vec![],
            });
        }
        _ => {
            return Ok(ActResult::Failed(
                "Give either find or propose, not both.".into(),
            ));
        }
    };
    Ok(ActResult::Completed(text))
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    List,
    Confirm(u64),
    Decline(u64),
    Add(Link),
    Split(u64, String, BTreeSet<String>),
}

fn parse(args: &[String]) -> Option<(Request, Option<PathBuf>)> {
    let (mut words, mut sessions) = (vec![], None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                let dir = args.next().filter(|dir| !dir.trim().is_empty())?;
                sessions = Some(PathBuf::from(dir));
            }
            flag if flag.starts_with("--") => return None,
            word => words.push(word),
        }
    }
    let all = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
    let request = match words.as_slice() {
        [] | ["list"] => Request::List,
        ["confirm", id] => Request::Confirm(id.parse().ok()?),
        ["decline", id] => Request::Decline(id.parse().ok()?),
        ["add", kind, name, accounts @ ..] => Request::Add(Link {
            entry: None,
            kind: Some(serde_json::from_value::<Kind>(json!(kind)).ok()?),
            name: Some((*name).into()),
            accounts: all(accounts),
            member_of: BTreeSet::new(),
            why: String::new(),
        }),
        ["split", id, name, accounts @ ..] if !accounts.is_empty() => {
            Request::Split(id.parse().ok()?, (*name).into(), all(accounts))
        }
        _ => return None,
    };
    Some((request, sessions))
}

fn failed(error: Error) -> Failure {
    match error {
        Error::Refused(why) => Failure::new(Exit::Usage, why.to_string()),
        Error::Store(Unsure(_)) => Failure::new(
            Exit::Session,
            "the directory could not be read or changed; try the same command again",
        ),
    }
}

/// # Errors
/// Returns the reason the directory cannot be read or changed.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let (request, sessions) = parse(args).ok_or_else(|| Failure::new(Exit::Usage, USAGE))?;
    let owner = Product::load()?.owner;
    let dir = match sessions {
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
    let lines = rt.block_on(async {
        let seat = crate::seat::select(&dir, database.as_deref(), &mut hidden).await?;
        let started = seat.start(book::NAME).await;
        started.map_err(|error| failed(error.into()))?;
        let directory = Directory::new(seat, owner.clone());
        let told = || crate::journals::of(&dir).map(|db| db.told(&owner));
        let told = match request {
            Request::Split(..) => told()?,
            _ => HashMap::new(),
        };
        run(&directory, request, &told).await.map_err(failed)
    })?;
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(Exit::Success)
}

async fn run(
    directory: &Directory,
    request: Request,
    told: &HashMap<String, Vec<SourceRef>>,
) -> Result<Vec<Value>, Error> {
    Ok(match request {
        Request::List => {
            let book = directory.book().await?;
            let entries = book.entries.values().map(shown);
            entries.chain(book.pending.iter().map(waiting)).collect()
        }
        Request::Confirm(id) => vec![shown(&directory.confirm(id, now()).await?)],
        Request::Decline(id) => {
            directory.decline(id, now()).await?;
            vec![json!({"proposal":id,"declined":true})]
        }
        Request::Add(link) => vec![shown(&directory.add(&link, now()).await?)],
        Request::Split(id, name, accounts) => {
            // No source names an account before messages are collected.
            let origin_of: &book::OriginOf<'_> =
                &|source| told.get(&source.id).cloned().map(book::Origin::Records);
            let conclusions = (&ENGINES[..], origin_of);
            let (entry, gone) = directory
                .split(id, &accounts, &name, conclusions, now())
                .await?;
            let mut line = shown(&entry);
            line["withdrawn_conclusions"] = json!(gone);
            vec![line]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn commands_name_one_change() {
        let request = |text: &str| parse(&words(text)).map(|(request, _)| request);
        assert_eq!(request("directory"), Some(Request::List));
        assert_eq!(request("directory confirm 3"), Some(Request::Confirm(3)));
        let (split, dir) = parse(&words("directory split 1 Nia mail:n --sessions d")).unwrap();
        let accounts = BTreeSet::from(["mail:n".to_owned()]);
        assert_eq!(split, Request::Split(1, "Nia".into(), accounts));
        assert_eq!(dir, Some("d".into()));
        for wrong in [
            "directory confirm",
            "directory confirm x",
            "directory add robot Nia",
            "directory split 1 Nia",
            "directory --all",
            "directory list --sessions",
        ] {
            assert_eq!(request(wrong), None, "{wrong}");
        }
    }
}
