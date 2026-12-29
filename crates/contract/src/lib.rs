// SPDX-License-Identifier: AGPL-3.0-only
//! What a product tells a core. The README beside this crate shows the folder a product writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use semver::Version;
use serde::Deserialize;

pub mod compatibility;
pub mod handoff;
mod read;

pub use read::{Fault, StartupError, Unreadable};

/// The contract format this version reads.
pub const FORMAT: &str = "unstable-1";

/// A product's whole contract, read and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract {
    /// The product's name, as a person and a model read it.
    pub name: String,
    /// The version the product was made for.
    pub made_for: Version,
    /// What the product may use. A switch the person has still decides.
    pub features: BTreeSet<Feature>,
    /// PostgreSQL schema names and their SQL migrations in version order, starting at 1.
    pub schemas: BTreeMap<String, Vec<String>>,
    /// Sorted by id.
    pub agents: Vec<AgentEntry>,
    pub world: Option<Setting>,
    pub texts: Texts,
    pub methods: Methods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// Agents have feelings toward the person and each other.
    Feelings,
    /// Agents live in a simulated world.
    World,
}

/// One agent. A field left out keeps the core's default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentEntry {
    /// The name of its file.
    #[serde(skip)]
    pub id: String,
    /// How it is called. Left out, a talking character has no name and a
    /// working agent goes by its ID. A description of somebody is not a name.
    #[serde(default)]
    pub name: String,
    /// What it is good at, in a line.
    #[serde(default)]
    pub specialty: String,
    /// Its character and way of speaking. It adds no rules.
    #[serde(default)]
    pub voice: String,
    pub model: Option<String>,
    /// How hard the model thinks, in a word the model takes.
    pub effort: Option<String>,
    pub timezone: Option<String>,
    /// `#` and six hexadecimal digits.
    pub color: Option<String>,
    #[serde(default)]
    pub domains: Vec<Domain>,
    /// Declared capabilities never grant tools or authorize actions.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Optional upper bound on the host's opening tool inventory.
    pub tools: Option<BTreeSet<String>>,
    pub conversation: Option<Workflow>,
    pub goal: Option<Workflow>,
    /// A single worker kit, independent of the parent's workflow.
    pub worker: Option<WorkKit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub how: String,
    pub what: String,
    pub capability: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub instructions: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkKit {
    pub kind: String,
    pub capability: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub instructions: String,
}

/// An area an agent handles.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Domain {
    pub area: String,
    pub label: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// At most one agent can be the product's default for an area.
    #[serde(default)]
    pub default: bool,
}

/// The product's description of its world in `world.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub setting: String,
    #[serde(default)]
    pub places: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Texts {
    /// Instructions every agent of the product gets, after those of the core.
    pub every_agent: Option<String>,
    /// The words the product's screen uses for its places, as part of one sentence. The core's rule on naming them takes
    /// it as an example, and has none without it.
    pub app_words: Option<String>,
}

/// Folders with the product's own methods. The method engine reads and checks what is inside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Methods {
    pub skills: Option<PathBuf>,
    pub kits: Option<PathBuf>,
    pub scenarios: Option<PathBuf>,
}
