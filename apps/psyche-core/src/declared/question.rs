// SPDX-License-Identifier: AGPL-3.0-only
//! One question about real work as a file holds it, and the questions that wait for a space.
use super::pictures::Pictures;
use psys_outlets::{At, BoxFuture, Owner, outlets::SourceRef, run::WorkerError};
use psys_types::FileRef;
use psys_world::space::{Agenda, Evidence, Matter, check};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub id: String,
    /// How they look at things. It is all a real room is told about anyone.
    #[serde(default)]
    pub perspective: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// Pictures and other files that are shown with it, by their path beside the questions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Those files as they are now. The core fills this in.
    #[serde(skip)]
    pub shown: Vec<FileRef>,
    /// Who sees it before the evidence is compared.
    #[serde(default)]
    pub to: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub id: String,
    pub question: String,
    /// When it is taken up, in Unix milliseconds. Left out, that is at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// When the decision is due, in Unix milliseconds.
    #[serde(default)]
    pub by: Option<u64>,
    #[serde(default = "members")]
    pub members: Vec<Member>,
    pub evidence: Vec<Item>,
    /// Only for a comparison: what the answer has to mention.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expect: Vec<Expected>,
}

/// A condition in the evidence. An answer that uses none of these words has missed it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expected {
    pub id: String,
    pub any: Vec<String>,
}

/// The question and each piece of evidence, by the name they can be withdrawn under in one
/// room. Another product may ask the same in the same store, and keeps its answer.
pub(crate) fn source(room: &str, owner: &Owner, matter: &str, part: &str) -> String {
    let (product, person) = (owner.product(), owner.person());
    format!("{room}/{product}/{person}/{matter}/{part}")
}

fn members() -> Vec<Member> {
    let member = |id: &str| Member {
        id: id.into(),
        perspective: String::new(),
    };
    vec![member("first"), member("second")]
}

/// Between the name of a question and the number of its second and later attempts.
const ATTEMPT: char = '~';

/// The name of one attempt at a question. The first is the question's own.
pub(crate) fn attempt(question: &str, number: u32) -> String {
    match number {
        0 | 1 => question.into(),
        n => format!("{question}{ATTEMPT}{n}"),
    }
}

/// The question that this attempt belongs to.
pub(crate) fn of_attempt(matter: &str) -> &str {
    match matter.rsplit_once(ATTEMPT) {
        Some((question, n)) if n.parse::<u32>().is_ok() => question,
        _ => matter,
    }
}

impl Question {
    /// The same words make the same matter, so that asking again finds the earlier advice. Any
    /// change makes a new one.
    pub fn matter(&self, room: &str, owner: &Owner, now: At) -> Matter {
        self.attempted(room, owner, now, 1)
    }

    /// The same matter under the name of this attempt. What an earlier one left does not
    /// touch it.
    pub fn attempted(&self, room: &str, owner: &Owner, now: At, number: u32) -> Matter {
        let mut words = json!(self).to_string();
        // Another picture under the same name is another question.
        let shown = self.evidence.iter().flat_map(|item| &item.shown);
        words.extend(shown.map(|file| file.sha256.as_str()));
        let digest = Sha256::digest(words);
        let id = format!(
            "{}-{}",
            self.id,
            base16ct::lower::encode_string(&digest[..4])
        );
        let id = attempt(&id, number);
        let source = |part: &str| SourceRef {
            id: source(room, owner, &id, part),
            revision: 1,
        };
        let shared = self.evidence.iter().all(|item| item.to.is_empty());
        // Nobody said who knows what. Deal it out, or everyone would say the same.
        let deal = shared && self.evidence.len() >= self.members.len();
        let evidence = self.evidence.iter().enumerate().map(|(n, item)| Evidence {
            files: item.shown.clone(),
            id: item.id.clone(),
            source: source(&item.id),
            text: item.text.clone(),
            to: match deal {
                true => vec![self.members[n % self.members.len()].id.clone()],
                false => item.to.clone(),
            },
        });
        Matter {
            cause: None,
            at: now,
            by: self.by.map(At),
            question: self.question.clone(),
            source: Some(source("question")),
            evidence: evidence.collect(),
            id,
        }
    }
}

/// The questions for one declared space, `spaces/<id>.json` in the home folder. The file is
/// read each time, so a question can be added while the space runs.
pub(crate) struct Questions {
    path: PathBuf,
    pictures: Pictures,
    /// Names the sources in the ledger.
    room: String,
    owner: Owner,
    members: Vec<String>,
    /// What was last wrong with the file, so that it is said once.
    wrong: Mutex<Option<String>>,
}

/// Where the questions for a space are, or the people who live in it.
pub(crate) fn path(home: &Path, space: &str) -> PathBuf {
    home.join("spaces").join(format!("{space}.json"))
}

impl Questions {
    pub fn new(home: &Path, space: &str, owner: Owner, members: Vec<String>) -> Self {
        Self {
            path: path(home, space),
            pictures: Pictures::new(home),
            room: format!("space/{space}"),
            owner,
            members,
            wrong: Mutex::default(),
        }
    }

    /// The questions, and why one of them has to wait.
    fn read(&self, now: At) -> Result<(Vec<Matter>, Option<String>), String> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok((vec![], None)),
            Err(error) => return Err(error.to_string()),
        };
        let mut asked: Vec<Question> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        // A picture that is not there holds back only the question that shows it.
        let mut waits = None;
        asked.retain_mut(|one| match self.show(one) {
            Ok(()) => true,
            Err(why) => {
                waits.get_or_insert(format!("{} waits, {why}", one.id));
                false
            }
        });
        // The product says who is in its spaces, whatever the file names.
        let members = self.members.iter().map(|id| Member {
            id: id.clone(),
            perspective: String::new(),
        });
        let members: Vec<_> = members.collect();
        let matters = asked.into_iter().map(|question| {
            let members = members.clone();
            let question = Question {
                members,
                ..question
            };
            let at = question.at.map_or(now, At);
            Matter {
                cause: None,
                at,
                ..question.matter(&self.room, &self.owner, now)
            }
        });
        let matters: Vec<_> = matters.collect();
        check(&matters, &self.members).map_err(|error| error.0)?;
        Ok((matters, waits))
    }

    fn show(&self, question: &mut Question) -> Result<(), String> {
        for item in &mut question.evidence {
            for name in &item.files {
                let file = self.pictures.named(name);
                item.shown.push(file.map_err(|e| format!("{name}: {e}"))?);
            }
        }
        Ok(())
    }
}

impl Agenda for Questions {
    /// A mistake in the file is the person's to correct. It must not end their conversation.
    fn matters(&self, now: At) -> BoxFuture<'_, Result<Vec<Matter>, WorkerError>> {
        Box::pin(async move {
            let (matters, wrong) = match self.read(now) {
                Ok((matters, waits)) => (matters, waits),
                Err(why) => (vec![], Some(format!("no question is taken, {why}"))),
            };
            let mut last = self.wrong.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(why) = &wrong
                && *last != wrong
            {
                let file = self.path.display();
                crate::report()(&format!("{file}: {why}"));
            }
            *last = wrong;
            Ok(matters)
        })
    }
}
