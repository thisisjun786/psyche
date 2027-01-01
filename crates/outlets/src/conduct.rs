// SPDX-License-Identifier: AGPL-3.0-only
//! What Lachesis hands out, in types that keep feeling away from work.
//! Whatever judges work takes a [`WorkInput`], and only [`Rules`] fit in one.
//!
//! ```compile_fail,E0308
//! use psys_outlets::conduct::{Voice, WorkInput};
//! let voice = Voice::default();
//! let _ = WorkInput { task: "report", due: None, rules: &voice };
//! ```
use crate::{
    At, Owner,
    canon::{Band, Register, Shade},
    commit::Unsure,
    projection::{self, ProjectionStore},
};
use serde::Serialize;
use std::collections::BTreeMap;

/// The parts of behavior a Core turned on. Any combination works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    pub rules: bool,
    pub growth: bool,
    pub feelings: bool,
}

/// What may guide work: approved rules and the agent's own preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Rules {
    approved: BTreeMap<String, String>,
    preferences: BTreeMap<String, String>,
    /// What the agent learned about itself, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    insights: Vec<String>,
}

impl Rules {
    /// Rules by ID. The ID names the stream, so equal IDs in two streams both hold.
    #[must_use]
    pub fn approved(&self) -> &BTreeMap<String, String> {
        &self.approved
    }

    #[must_use]
    pub fn preferences(&self) -> &BTreeMap<String, String> {
        &self.preferences
    }

    #[must_use]
    pub fn insights(&self) -> &[String] {
        &self.insights
    }
}

/// How an agent speaks now. It has shades and no numbers, and nothing turns it
/// into [`Rules`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voice {
    pub name: Option<String>,
    pub personality: Option<String>,
    pub tone: Option<String>,
    /// The strongest shade that shows, and whether it is strong.
    pub mood: Option<(Shade, bool)>,
    pub closeness: Band,
    pub address: Option<String>,
    pub register: Option<Register>,
}

/// All that a judgment about work sees.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct WorkInput<'a> {
    pub task: &'a str,
    #[serde(serialize_with = "millis")]
    pub due: Option<At>,
    pub rules: &'a Rules,
}

// serde passes the field by reference.
#[allow(clippy::ref_option)]
fn millis<S: serde::Serializer>(at: &Option<At>, out: S) -> Result<S::Ok, S::Error> {
    at.map(|at| at.0).serialize(out)
}

impl WorkInput<'_> {
    /// The bytes for the judge. The same input always gives the same bytes.
    #[must_use]
    pub fn request(&self) -> String {
        serde_json::to_string(self).expect("a request of plain fields")
    }
}

/// The initial settings of an agent. A starting point: whatever the agent
/// became since wins, and nothing here can lock it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Initial {
    pub name: String,
    pub personality: String,
    pub tone: String,
    /// By topic.
    pub preferences: BTreeMap<String, String>,
}

/// The streams one conversation reads.
#[derive(Clone, Copy, Debug)]
pub struct Streams<'a> {
    pub conversation: &'a Owner,
    /// `None` outside a project.
    pub project: Option<&'a Owner>,
    /// The agent toward whoever it speaks with.
    pub relation: &'a Owner,
}

/// Read what the Core turned on. A part that is off is never read, and the
/// others stay as they are. Call [`projection::sync`] on the streams first.
///
/// # Errors
/// The store could not answer.
pub async fn conduct(
    store: &dyn ProjectionStore,
    parts: Parts,
    initial: &Initial,
    streams: Streams<'_>,
    now: At,
) -> Result<(Rules, Voice), Unsure> {
    let filled = |text: &str| (!text.trim().is_empty()).then(|| text.to_owned());
    let mut rules = Rules {
        preferences: initial.preferences.clone(),
        ..Rules::default()
    };
    let mut voice = Voice {
        name: filled(&initial.name),
        personality: filled(&initial.personality),
        tone: filled(&initial.tone),
        ..Voice::default()
    };
    if parts.rules {
        let own = [
            ("agent", Some(streams.conversation)),
            ("project", streams.project),
        ];
        for (label, owner) in own {
            let Some(owner) = owner else { continue };
            for (id, rule) in projection::rules(store, owner).await? {
                if let Some(text) = rule.text {
                    rules.approved.insert(format!("{label}/{id}"), text);
                }
            }
        }
    }
    if parts.growth {
        for (aspect, text) in projection::persona(store, streams.conversation).await? {
            match aspect.as_str() {
                "name" => voice.name = Some(text),
                "personality" => voice.personality = Some(text),
                "tone" => voice.tone = Some(text),
                key if key.starts_with(projection::INSIGHT) => rules.insights.push(text),
                // One without a topic keeps its whole key, apart from any topic.
                key => {
                    let topic = key.strip_prefix(projection::TOPIC).unwrap_or(key);
                    rules.preferences.insert(topic.into(), text);
                }
            }
        }
    }
    if parts.feelings {
        let mood = projection::mood(store, streams.conversation, now).await?;
        voice.mood = mood.shade();
        let closeness = projection::closeness(store, streams.relation, now).await?;
        voice.closeness = closeness.band();
        let address = projection::address(store, streams.relation).await?;
        voice.address = address.name;
        voice.register = address.register;
    }
    Ok((rules, voice))
}
