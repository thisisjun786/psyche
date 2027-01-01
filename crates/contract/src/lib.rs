// SPDX-License-Identifier: AGPL-3.0-only
//! What a product tells a core. The README beside this crate shows the folder a product writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use semver::Version;
use serde::Deserialize;

pub mod compatibility;
pub mod core;
pub mod handoff;
pub mod outbound;
pub mod placement;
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
    /// The official packs whose methods the product uses, by name. Without one
    /// the product has no methods but its own. The core knows which packs exist.
    pub packs: Vec<String>,
    /// What the Core that attaches the engines declares. `None` keeps the
    /// arrangement of the core that reads this contract.
    pub core: Option<core::CoreDeclaration>,
    /// PostgreSQL schema names and their SQL migrations in version order, starting at 1.
    pub schemas: BTreeMap<String, Vec<String>>,
    /// External tool servers by name. The core starts or contacts them, and its
    /// own approval still decides about each call.
    pub mcp_servers: BTreeMap<String, ToolServer>,
    /// How the product learns what people think of its work.
    pub feedback: Feedback,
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
    /// Agents can call their tools from a short program.
    CodeMode,
}

/// What is kept about how people take the work. A product that says nothing keeps
/// what shows by itself and asks nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Feedback {
    /// What shows while people work, such as an approval, a correction or a
    /// check that passed.
    pub signals: bool,
    /// A person can call an answer good or bad and say why in a few words.
    pub explicit: bool,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            signals: true,
            explicit: false,
        }
    }
}

/// A server that offers tools over the Model Context Protocol. It has either a
/// `command` that runs on this computer or the `url` of a Streamable HTTP
/// endpoint. A setting that names a variable never holds its value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolServer {
    /// What it is for, in a line the model reads.
    #[serde(default)]
    pub about: String,
    /// A program in `PATH` or an absolute path.
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables that the program gets besides the basic ones.
    #[serde(default)]
    pub env: Vec<String>,
    pub url: Option<String>,
    /// The environment variable that holds the bearer token for `url`.
    pub token_env: Option<String>,
    /// Put its tools into the opening. Otherwise the model looks them up when a
    /// task needs one, and the opening stays small.
    #[serde(default)]
    pub eager: bool,
    /// Tools of this server that change nothing, in its own spelling. They run
    /// without a question, also in plan mode and in programs. List only what the
    /// product has checked. What the server says about its tools never counts.
    #[serde(default)]
    pub read_only: Vec<String>,
    /// The longest one call may take, from 1 to 3600.
    pub timeout_seconds: Option<u16>,
}

impl ToolServer {
    /// What is wrong with this server under `name`, if anything.
    #[must_use]
    pub fn problem(&self, name: &str) -> Option<&'static str> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if name.is_empty() || name.len() > 32 || !name.bytes().all(plain) {
            return Some("its name takes up to 32 small letters, digits and -");
        }
        if self.about.chars().any(char::is_control) {
            return Some("about must be one line");
        }
        if !matches!(self.timeout_seconds, None | Some(1..=3600)) {
            return Some("timeout_seconds goes from 1 to 3600");
        }
        if self.read_only.iter().any(|tool| tool.trim().is_empty()) {
            return Some("read_only takes the names of tools");
        }
        match (&self.command, &self.url) {
            (Some(_), None) if self.token_env.is_some() => Some("token_env belongs to a url"),
            (None, Some(_)) if !self.args.is_empty() || !self.env.is_empty() => {
                Some("args and env belong to a command")
            }
            (Some(_), None) | (None, Some(_)) => None,
            _ => Some("it needs either a command or a url"),
        }
    }
}

/// How an agent behaves toward the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conduct {
    /// It carries out tasks, checks them and reports.
    Work,
    /// It talks as itself. A goal it is given is still work.
    Conversation,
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
    /// Its initial personality. Like every [initial setting](core::InitialSettings)
    /// it is a starting point, and nothing locks it.
    #[serde(default)]
    pub personality: String,
    /// Its first preferences, by topic.
    #[serde(default)]
    pub preferences: BTreeMap<String, String>,
    /// Left out, an agent that declares capabilities or a procedure works, and
    /// any other one talks.
    pub conduct: Option<Conduct>,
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
    /// Kinds of work the agent moves between in one conversation. Each kit is
    /// opened when a task calls for it, so none adds its text to the opening.
    #[serde(default)]
    pub kits: Vec<KitEntry>,
}

impl AgentEntry {
    /// Where the agent starts. What it becomes later wins over all of this.
    #[must_use]
    pub fn initial(&self) -> core::InitialSettings<'_> {
        core::InitialSettings {
            name: &self.name,
            personality: &self.personality,
            base_tone: &self.voice,
            preferences: &self.preferences,
        }
    }

    /// Every tool name the agent declares, with the field that holds it. The
    /// core knows which tools exist.
    pub fn declared_tools(&self) -> impl Iterator<Item = (&'static str, &str)> {
        fn of<'a>(
            field: &'static str,
            tools: impl IntoIterator<Item = &'a String>,
        ) -> impl Iterator<Item = (&'static str, &'a str)> {
            tools.into_iter().map(move |name| (field, name.as_str()))
        }
        of("tools", self.tools.iter().flatten())
            .chain(of(
                "conversation.tools",
                self.conversation.iter().flat_map(|w| &w.tools),
            ))
            .chain(of("goal.tools", self.goal.iter().flat_map(|w| &w.tools)))
            .chain(of(
                "worker.tools",
                self.worker.iter().flat_map(|w| &w.tools),
            ))
            .chain(of("kits.tools", self.kits.iter().flat_map(|k| &k.tools)))
    }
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

/// One kind of work of an agent. A bare name stands for a kit of the method
/// engine. A mapping describes a kit of the product's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KitEntry {
    pub kind: String,
    /// When to use it, in one line.
    pub about: String,
    /// Tools the work cannot do without. Naming one grants nothing.
    pub tools: Vec<String>,
    /// The guidance added when the work begins.
    pub instructions: String,
    /// How hard a dedicated run of this kind should think.
    pub effort: Option<String>,
}

impl<'de> Deserialize<'de> for KitEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, Visitor, value::MapAccessDeserializer};

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Own {
            kind: String,
            about: String,
            #[serde(default)]
            tools: Vec<String>,
            instructions: String,
            effort: Option<String>,
        }

        struct Entry;
        impl<'de> Visitor<'de> for Entry {
            type Value = KitEntry;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("the name of a kit, or a kit with kind, about and instructions")
            }
            fn visit_str<E: Error>(self, kind: &str) -> Result<KitEntry, E> {
                Ok(KitEntry {
                    kind: kind.into(),
                    ..KitEntry::default()
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<KitEntry, A::Error> {
                let own = Own::deserialize(MapAccessDeserializer::new(map))?;
                Ok(KitEntry {
                    kind: own.kind,
                    about: own.about,
                    tools: own.tools,
                    instructions: own.instructions,
                    effort: own.effort,
                })
            }
        }
        deserializer.deserialize_any(Entry)
    }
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
