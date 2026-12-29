//! Typed cards. Only [`super::DesignMap::load`] builds them, after every check has passed.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::labels;

macro_rules! words {
    ($(#[$doc:meta])* $ty:ident { $($variant:ident => $word:literal, $label:expr;)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
        pub enum $ty { $(#[serde(rename = $word)] $variant),+ }
        impl $ty {
            pub const ALL: &[Self] = &[$(Self::$variant),+];
            pub const WORDS: &[&str] = &[$($word),+];
            #[must_use]
            pub fn word(self) -> &'static str { match self { $(Self::$variant => $word),+ } }
            #[must_use]
            pub fn label(self) -> &'static str { match self { $(Self::$variant => $label),+ } }
        }
    };
}

words!(Kind { Mechanism => "mechanism", labels::MECHANISM; Pillar => "pillar", labels::PILLAR; });
words!(Group { Module => "module", "module"; Pillar => "pillar", "pillar"; });
words!(Tier { P0 => "P0", labels::P0; P1 => "P1", labels::P1; P2 => "P2", labels::P2; });
words!(Status {
    Shallow => "shallow", labels::SHALLOW;
    InProgress => "in_progress", labels::IN_PROGRESS;
    Planned => "planned", labels::PLANNED;
    Verified => "verified", labels::VERIFIED;
});
words!(Dialogue { Needed => "needed", labels::NEEDED; Aligned => "aligned", labels::ALIGNED; });
words!(
    /// An open gate keeps every card it names out of implementation.
    DecisionKind {
        Gate => "gate", labels::GATE;
        Changed => "changed", labels::CHANGED;
        Decided => "decided", labels::DECIDED;
    }
);

#[derive(Debug, Clone, Deserialize)]
pub struct Map {
    pub project: Project,
    pub engines: Vec<Engine>,
    pub milestones: Option<Vec<Milestone>>,
    pub items: Vec<Item>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub issue_language: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Engine {
    pub id: String,
    pub group: Group,
    pub name: String,
    pub alias: String,
    pub role: String,
    pub live_paths: Vec<String>,
    pub ignore_paths: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Milestone {
    pub id: String,
    pub label: String,
    pub version: Option<String>,
    pub note: Option<String>,
    pub github_milestone: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub tier: Tier,
    pub engine: String,
    pub title: String,
    pub en_title: Option<String>,
    pub milestone: Option<String>,
    pub refs: Vec<String>,
    pub adrs: Vec<String>,
    pub status: Status,
    pub dialogue: Option<Dialogue>,
    pub scene: String,
    pub must_keep: Vec<String>,
    pub not_enough: Vec<String>,
    pub current_gap: Option<String>,
    pub evidence: Vec<String>,
    #[serde(default)]
    pub decision_lines: Vec<DecisionLine>,
    pub target_repo: String,
    pub live_paths: Vec<String>,
    pub ignore_paths: Vec<String>,
    pub done_when: Vec<String>,
    pub issues: Vec<u64>,
    pub proof: Option<Proof>,
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DecisionLine {
    pub name: String,
    pub line: String,
}
/// Where a card's completion was checked.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Proof {
    pub commit: String,
    pub checked_at: String,
    pub evidence: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Evidence {
    #[serde(rename = "ref")]
    pub source: String,
    pub kind: String,
    pub date: String,
    pub finding: String,
    pub takeaway: Option<String>,
    pub avoid: Option<String>,
    pub question: Option<String>,
    pub limit: Option<String>,
    pub url: Option<String>,
}
/// One entry of the decision feed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub id: String,
    pub kind: DecisionKind,
    pub date: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    pub now: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_ids: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Feed {
    pub entries: Vec<Decision>,
}

pub type EvidenceFiles = BTreeMap<String, Evidence>;

impl Milestone {
    pub(super) fn title(&self) -> String {
        match &self.version {
            Some(version) if !self.label.contains(version.as_str()) => {
                format!("{version} · {}", self.label)
            }
            _ => self.label.clone(),
        }
    }
}
