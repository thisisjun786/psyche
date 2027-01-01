//! A design map records why a product is built the way it is: cards with
//! acceptance criteria, a feed of decisions and the evidence behind them.
//!
//! The host supplies a [`Checkout`]. Loading runs every check, so a
//! [`DesignMap`] in hand is always valid and each edit yields another valid
//! map. This module writes no files, opens no issues and approves nothing.
mod check;
mod edit;
mod labels;
mod render;
mod schema;
mod status;

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use psys_outlets::envelope::Card;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use render::Format;
pub use schema::*;

const MAP: &str = ".design-map/map.json";
const FEED: &str = ".design-map/decisions.json";

/// Read access to one repository, by path relative to its root with `/`
/// separators. The host decides which files these calls may reach.
pub trait Checkout {
    /// The file's text, or `None` when there is no such file.
    fn read(&self, path: &str) -> io::Result<Option<String>>;
    fn exists(&self, path: &str) -> bool;
    /// Names directly inside a folder, or none when there is no such folder.
    /// The empty path is the root.
    fn list(&self, path: &str) -> io::Result<Vec<String>>;
    /// Whether the repository has this commit. `None` when the host cannot
    /// tell, as in a shallow clone. An unknown commit is not refused.
    fn has_commit(&self, _sha: &str) -> Option<bool> {
        None
    }
    /// Whether a line of the code outside the map and its documents matches
    /// this extended regular expression. `None` when the host does not search.
    fn has_code(&self, _pattern: &str) -> Option<bool> {
        None
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Missing required file: {0}")]
    Missing(String),
    #[error("Cannot read {0}: {1}")]
    Read(String, #[source] io::Error),
    #[error("Invalid JSON in {0}: {1}")]
    Json(String, #[source] serde_json::Error),
    #[error("Design map validation failed:\n  - {}", .0.join("\n  - "))]
    Refused(Vec<String>),
    #[error("Unknown design map item: {0}")]
    UnknownItem(String),
    #[error("\"{0}\" still needs its owner's dialogue. Resolve its open gates first.")]
    DialogueNeeded(String),
    #[error(
        "Decision \"{0}\" is already recorded with different content. Record the change under a new ID."
    )]
    Recorded(String),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("\"{0}\" has failed, missing or unrelated checks")]
    Unverified(String),
}

/// A checked map with its decision feed and evidence.
#[derive(Debug, Clone)]
pub struct DesignMap {
    raw_map: Value,
    raw_feed: Value,
    raw_evidence: BTreeMap<String, Value>,
    map: Map,
    decisions: Vec<Decision>,
    evidence: EvidenceFiles,
    crates: usize,
}

/// An issue the host may open. Nothing has been sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDraft {
    pub repo: String,
    pub title: String,
    /// The card's brief, in the language of the map.
    pub body: String,
    /// Milestone titles to try, best first.
    pub milestones: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// The card already names these issues. Open no other.
    Linked {
        repo: String,
        numbers: Vec<u64>,
    },
    Draft(IssueDraft),
}

fn read(checkout: &dyn Checkout, path: &str) -> Result<Option<String>, Error> {
    checkout.read(path).map_err(|e| Error::Read(path.into(), e))
}

fn json(checkout: &dyn Checkout, path: &str) -> Result<Value, Error> {
    let text = read(checkout, path)?.ok_or_else(|| Error::Missing(path.into()))?;
    serde_json::from_str(&text).map_err(|e| Error::Json(path.into(), e))
}

fn typed<T: DeserializeOwned>(value: &Value, label: &str) -> Result<T, Error> {
    T::deserialize(value).map_err(|e| Error::Refused(vec![format!("{label}: {e}")]))
}

impl DesignMap {
    /// Read `.design-map/` and refuse it unless every check passes.
    pub fn load(checkout: &dyn Checkout) -> Result<Self, Error> {
        const FOLDER: &str = ".design-map/evidence";
        let map = json(checkout, MAP)?;
        let feed = json(checkout, FEED)?;
        let mut evidence = BTreeMap::new();
        for file in checkout
            .list(FOLDER)
            .map_err(|e| Error::Read(FOLDER.into(), e))?
        {
            if let Some(id) = file.strip_suffix(".json").filter(|id| !id.is_empty()) {
                evidence.insert(id.into(), json(checkout, &format!("{FOLDER}/{file}"))?);
            }
        }
        Self::checked(map, feed, evidence, checkout)
    }

    fn checked(
        raw_map: Value,
        raw_feed: Value,
        raw_evidence: BTreeMap<String, Value>,
        checkout: &dyn Checkout,
    ) -> Result<Self, Error> {
        let crates = check::run(&raw_map, &raw_feed, &raw_evidence, checkout)?;
        let feed: Feed = typed(&raw_feed, "decisions.json")?;
        Ok(Self {
            map: typed(&raw_map, "map.json")?,
            decisions: feed.entries,
            evidence: raw_evidence
                .iter()
                .map(|(id, file)| Ok((id.clone(), typed(file, id)?)))
                .collect::<Result<_, Error>>()?,
            raw_map,
            raw_feed,
            raw_evidence,
            crates,
        })
    }

    pub fn map(&self) -> &Map {
        &self.map
    }
    pub fn decisions(&self) -> &[Decision] {
        &self.decisions
    }
    pub fn evidence(&self) -> &EvidenceFiles {
        &self.evidence
    }
    /// Cargo workspace members covered by the engines' live paths.
    pub fn crates(&self) -> usize {
        self.crates
    }

    pub fn item(&self, id: &str) -> Result<&Item, Error> {
        self.map
            .items
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(|| Error::UnknownItem(id.into()))
    }

    /// The cards of a goal, as its ledger takes them.
    ///
    /// # Errors
    /// Names every card that is not on the map.
    pub fn cards(&self, ids: &[&str]) -> Result<Vec<Card>, Error> {
        let missing: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| self.item(id).is_err())
            .collect();
        if !missing.is_empty() {
            return Err(Error::UnknownItem(missing.join(", ")));
        }
        ids.iter()
            .map(|id| {
                let item = self.item(id)?;
                Ok(Card {
                    id: item.id.clone(),
                    done_when: item.done_when.clone(),
                })
            })
            .collect()
    }

    /// An open gate outweighs whatever the card itself says.
    #[must_use]
    pub fn dialogue(&self, item: &Item) -> Dialogue {
        let gated = self
            .decisions
            .iter()
            .any(|d| d.kind == DecisionKind::Gate && d.item_ids.contains(&item.id));
        if gated {
            Dialogue::Needed
        } else {
            item.dialogue.unwrap_or(Dialogue::Aligned)
        }
    }

    fn aligned(&self, id: &str) -> Result<&Item, Error> {
        let item = self.item(id)?;
        match self.dialogue(item) {
            Dialogue::Aligned => Ok(item),
            Dialogue::Needed => Err(Error::DialogueNeeded(id.into())),
        }
    }

    fn linked<'a>(&'a self, item: &'a Item) -> Vec<Linked<'a>> {
        let own = item.decision_lines.iter().map(|d| Linked {
            name: &d.name,
            line: &d.line,
            entry: None,
        });
        let feed = self
            .decisions
            .iter()
            .filter(|d| d.item_ids.contains(&item.id));
        let feed = feed.map(|d| Linked {
            name: &d.title,
            line: &d.now,
            entry: Some(d),
        });
        let mut seen = BTreeSet::new();
        own.chain(feed)
            .filter(|d| seen.insert((d.name, d.line)))
            .collect()
    }

    /// Prepare an implementation issue. Refused while the card needs dialogue.
    pub fn issue(&self, id: &str, title: Option<&str>) -> Result<Issue, Error> {
        let item = self.aligned(id)?;
        let repo = item.target_repo.clone();
        if !item.issues.is_empty() {
            return Ok(Issue::Linked {
                repo,
                numbers: item.issues.clone(),
            });
        }
        let english = self.map.project.issue_language.as_deref() != Some("ko");
        let title = title.or(item.en_title.as_deref().filter(|_| english));
        let title = match title {
            Some(title)
                if title.trim().is_empty()
                    || title.contains(['\r', '\n'])
                    || (english && check::not_one_english_line(title)) =>
            {
                return Err(Error::Invalid("issue title"));
            }
            Some(title) => title.into(),
            None if english => {
                let slug = id.split_once('/').map_or(id, |(_, slug)| slug);
                format!("feat({}): {slug}", item.engine)
            }
            None => self.heading(item),
        };
        let release = self
            .map
            .milestones
            .iter()
            .flatten()
            .find(|m| Some(&m.id) == item.milestone.as_ref());
        let milestones = match release.and_then(|m| m.github_milestone.clone()) {
            Some(title) => vec![title],
            None => release
                .and_then(|m| m.version.clone())
                .into_iter()
                .chain(release.map(|m| m.label.clone()))
                .chain(item.milestone.clone())
                .collect(),
        };
        Ok(Issue::Draft(IssueDraft {
            repo,
            title,
            body: self.brief(id, Format::Issue)?,
            milestones,
        }))
    }
}

struct Linked<'a> {
    name: &'a str,
    line: &'a str,
    entry: Option<&'a Decision>,
}
