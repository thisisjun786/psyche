// SPDX-License-Identifier: AGPL-3.0-only
//! Serves the `space` tool: the person says what they want, and the agent opens it, looks it up,
//! lets it rest or removes it.
use super::opened::{Brief, By, Everything, Kind, Piece, id, short};
use crate::{
    live::{
        Wall,
        space::{Act, change},
    },
    pieria::people::Cast,
    screens,
};
use psys_kit::{
    served::Serves,
    space::{TOOL, kind},
};
use psys_model::Clock as _;
use psys_outlets::{BoxFuture, canon::Ending, outlets::SourceRef, run::CallProfile};
use psys_session_journal::{Sessions, tools::Effect};
use psys_types::{ActResult, Entry, FileRef, Kind as Reach, SessionKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Do {
    Open,
    List,
    Show,
    Stop,
    Forget,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    text: String,
    #[serde(default)]
    files: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "do")]
    what: Do,
    id: Option<String>,
    kind: Option<Kind>,
    title: Option<String>,
    question: Option<String>,
    #[serde(default)]
    evidence: Vec<Item>,
    #[serde(default)]
    always_on: bool,
    people: Option<Value>,
}

/// What the tool works on, once the conversation is open.
pub(crate) struct Desk {
    pub all: Arc<Everything>,
    /// Rings when there is something new to run.
    pub bell: Arc<Notify>,
    pub db: Sessions,
    pub key: SessionKey,
    pub folder: Option<PathBuf>,
    pub cast: Cast,
    pub profile: CallProfile,
}

/// Empty until the engines start.
#[derive(Clone, Default)]
pub(crate) struct Spaces(Arc<OnceLock<Desk>>);

impl Spaces {
    pub fn bind(&self, desk: Desk) {
        // One session has one set of spaces.
        let _ = self.0.set(desk);
    }

    pub fn desk(&self) -> Option<&Desk> {
        self.0.get()
    }
}

/// A message of the person.
struct Said {
    source: SourceRef,
    text: String,
    files: Vec<FileRef>,
}

/// Line breaks do not change a quote.
fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What nobody has to say about people in a story.
fn filled(mut people: Value, now: u64) -> Value {
    let offset = psys_session_journal::utc_offset_min(psys_types::At(now)).unwrap_or(0);
    let usual = |value: &mut Value, name: &str, usual: Value| {
        if let Some(fields) = value.as_object_mut() {
            fields.entry(name).or_insert(usual);
        }
    };
    usual(&mut people, "begin", now.into());
    usual(&mut people, "utc_offset_min", offset.into());
    for one in people["cast"].as_array_mut().into_iter().flatten() {
        let name = one["id"].clone();
        usual(one, "name", name);
        usual(one, "wakes", (7 * 60).into());
        usual(one, "sleeps", (23 * 60).into());
    }
    people
}

impl Desk {
    /// The messages that stand, the latest first.
    fn said(&self) -> Result<Vec<Said>, String> {
        let entries = self.db.entries(&self.key);
        let entries = entries.map_err(|_| "cannot read this conversation")?;
        let standing = entries.items.iter().rev();
        let standing = standing.filter(|item| !entries.withdrawn.contains(&item.seq));
        let all = standing.filter_map(|item| match &item.event {
            Entry::Words(message) => Some(Said {
                source: psys_kit::evidence::source(&self.key, item, &entries.origins),
                text: plain(&message.text),
                files: message.files.clone(),
            }),
            _ => None,
        });
        let all: Vec<_> = all.collect();
        match all.is_empty() {
            true => Err("nobody has written anything here yet".into()),
            false => Ok(all),
        }
    }

    fn brief(&self, asked: Request) -> Result<Brief, String> {
        let kind = asked
            .kind
            .ok_or("open needs a kind, or the id of a space that was stopped")?;
        let said = self.said()?;
        let source = said[0].source.clone();
        let mut from = BTreeSet::from([(source.id.clone(), source.revision)]);
        let question = asked.question.unwrap_or_default().trim().to_owned();
        let mut evidence = vec![];
        for item in asked.evidence {
            let mut shown = vec![];
            for name in &item.files {
                let with = |one: &Said| one.files.iter().find(|file| file.name == *name).cloned();
                let found = said
                    .iter()
                    .find_map(|one| Some((with(one)?, one.source.clone())));
                let why = || format!("no file {name:?} came with a message of this person");
                let (file, with) = found.ok_or_else(why)?;
                from.insert((with.id, with.revision));
                shown.push(file);
            }
            let words = plain(&item.text);
            if words.is_empty() && shown.is_empty() {
                continue;
            }
            // Words that stand in an earlier message go when that message does.
            let quoted = said.iter().find(|one| one.text.contains(&words));
            let of = quoted.map_or(&source, |one| &one.source);
            evidence.push(Piece::new(item.text.trim(), shown, of));
        }
        let title = asked.title.filter(|title| !title.trim().is_empty());
        let mut folder = None;
        let mut words = json!({"question":question,"evidence":evidence,"from":source.id});
        match kind {
            _ if kind.is_room() => {
                if question.is_empty() {
                    return Err("this needs a question that is complete in itself".into());
                }
                if evidence.len() < 2 || evidence[1..].iter().all(|one| *one == evidence[0]) {
                    return Err("this needs at least two different pieces of evidence".into());
                }
            }
            Kind::Watch => {
                let here = self.folder.as_ref();
                let here = here.ok_or("you may not read files here, so nothing can be followed")?;
                let here = here.to_string_lossy().into_owned();
                // One folder has one watch of each sort, however often it is asked for.
                words = json!({"folder":here,"always_on":asked.always_on});
                folder = Some(here);
            }
            _ => {}
        }
        let people = match kind {
            Kind::Life => {
                let people = asked.people.ok_or("life needs people and places")?;
                words["people"] = people.clone();
                Some(filled(people, Wall.now().0))
            }
            _ => None,
        };
        let id = id(kind, &self.key.owner, &words.to_string());
        let usual = match kind {
            Kind::Watch => folder.clone().unwrap_or_default(),
            Kind::Life => id.clone(),
            _ => question.clone(),
        };
        let brief = Brief {
            title: short(title.as_deref().unwrap_or(&usual), 80),
            id,
            kind,
            by: By::Person,
            question,
            from: from.into_iter().collect(),
            evidence: match kind.is_room() {
                true => evidence,
                false => vec![],
            },
            always_on: asked.always_on && !kind.is_room(),
            folder,
            people,
        };
        if let Some(people) = &brief.people {
            // Said here, where the model can still correct it.
            let space = crate::declared::space(&brief.space(), 20).map_err(|why| why.1)?;
            let stream = crate::declared::owner(&brief.id, &self.all.catalog.home);
            let stream = stream.map_err(|why| why.1)?;
            let seat = self.all.catalog.seat.clone();
            super::told(people, &space, &stream, seat, &self.profile, &self.cast)?;
        }
        Ok(brief)
    }

    async fn open(&self, asked: Request) -> Result<Value, String> {
        let catalog = &self.all.catalog;
        let id = match &asked.id {
            Some(id) => id.clone(),
            None => {
                let mut brief = self.brief(asked)?;
                let (first, mut again) = (brief.id.clone(), 1);
                let fresh = loop {
                    let opened = catalog.open(&brief, Wall.now()).await;
                    let fresh = opened.map_err(|why| why.0)?;
                    if fresh || brief.kind != Kind::Watch || self.stands(&brief.id).await? {
                        break fresh;
                    }
                    // It went with the message that asked for it, or was forgotten, and its name
                    // stays taken. The folder can still be followed again.
                    again += 1;
                    brief.id = format!("{first}-{again}");
                };
                let id = brief.id.clone();
                if fresh {
                    self.bell.notify_one();
                    return Ok(json!({"id":id,"opened":true,"always_on":brief.always_on,
                        "note":"It works beside this conversation. What it comes to is told here by itself."}));
                }
                id
            }
        };
        match catalog.ended(&id).await.map_err(|why| why.0)? {
            Some(Ending::Stopped) => {
                let started = change(&catalog.seat, &catalog.home, &id, Act::Start).await;
                self.bell.notify_one();
                started.map_err(|why| why.1)
            }
            Some(Ending::Forgotten) => Err(format!("the space {id} was forgotten for good")),
            None if self.show(&id).await.is_ok() => Ok(json!({"id":id,"already_open":true})),
            None => Err(missing(&id)),
        }
    }

    /// Whether nobody took this space back. It may rest.
    async fn stands(&self, id: &str) -> Result<bool, String> {
        let catalog = &self.all.catalog;
        if catalog.ended(id).await.map_err(|why| why.0)? == Some(Ending::Forgotten) {
            return Ok(false);
        }
        let all = catalog.all().await.map_err(|why| why.0)?;
        Ok(all.iter().any(|one| one.brief.id == id))
    }

    async fn show(&self, id: &str) -> Result<Value, String> {
        let found = self.all.show(id).await.map_err(|why| why.0)?;
        found.ok_or_else(|| missing(id))
    }

    async fn answer(&self, asked: Request) -> Result<Value, String> {
        let named = || {
            asked
                .id
                .clone()
                .ok_or("name the id of the space, from list")
        };
        let catalog = &self.all.catalog;
        match asked.what {
            Do::Open => self.open(asked).await,
            Do::List => {
                let all = self.all.list().await.map_err(|why| why.0)?;
                Ok(json!({"spaces":all}))
            }
            Do::Show => self.show(&named()?).await,
            act @ (Do::Stop | Do::Forget) => {
                let id = named()?;
                let act = match act {
                    Do::Stop => Act::Stop(None),
                    _ => Act::Forget(None),
                };
                self.show(&id).await?;
                let said = change(&catalog.seat, &catalog.home, &id, act).await;
                self.bell.notify_one();
                said.map_err(|why| why.1)
            }
        }
    }
}

fn missing(id: &str) -> String {
    format!("there is no space {id}. Look with list")
}

impl Serves for Spaces {
    fn kind(&self, args: &str) -> Reach {
        kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let request: Request = screens::parse(TOOL, args)?;
        let spaces = self.clone();
        Ok(Box::pin(async move {
            let Some(desk) = spaces.desk() else {
                return ActResult::Failed("The engines are still starting.".into());
            };
            match desk.answer(request).await {
                Ok(answer) => ActResult::Completed(answer.to_string()),
                Err(cause) => ActResult::Failed(cause),
            }
        }))
    }

    /// The same call opens the same space and ends it once, so looking is enough.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>> {
        screens::parse::<Request>(TOOL, args).ok()?;
        Some(Box::pin(async { Effect::Unknown }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_story_needs_only_people_and_places() {
        let people = json!({"cast":[{"id":"ada","character":"Curious","home":"house"}],
            "places":[{"id":"house","name":"The house"}]});
        let all = filled(people, 1_000);
        assert_eq!(all["begin"], 1_000);
        assert_eq!(all["cast"][0]["name"], "ada");
        assert_eq!(all["cast"][0]["sleeps"], 23 * 60);
    }
}
