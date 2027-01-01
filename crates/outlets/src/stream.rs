// SPDX-License-Identifier: AGPL-3.0-only
//! Whose record it is. The three agent engines name their streams here, so that
//! two agents of a project read one rule and another project never sees it.
use psys_types::Owner;

/// The agent engines, by the name they commit under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EngineId {
    /// Memory and cognition.
    Atropos,
    /// Behavior, judgment and persona.
    Lachesis,
    /// World and spaces.
    Clotho,
}

impl EngineId {
    pub const ALL: [Self; 3] = [Self::Atropos, Self::Lachesis, Self::Clotho];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Atropos => "atropos",
            Self::Lachesis => "lachesis",
            Self::Clotho => "clotho",
        }
    }

    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|engine| engine.name() == name)
    }

    /// The engine behind a name in the ledger. Lachesis keeps committing as
    /// `pieria`, so that its streams go on where an earlier version left them.
    #[must_use]
    pub fn writer(name: &str) -> Option<Self> {
        match name {
            LACHESIS => Some(Self::Lachesis),
            name => Self::of(name),
        }
    }
}

/// The name Lachesis commits under.
pub const LACHESIS: &str = "pieria";
/// The name the village commits under.
pub const WORLD: &str = "world";
/// Begins the name that a space commits under, before its ID.
pub const SPACE: &str = "space/";

/// Marks the agent part of an [`Owner`] that stands for something other than an
/// agent. The contract allows no such agent ID, and [`Scope::owner`] refuses one.
const SHARED: char = '@';

/// The four scopes of ownership, and the stream of one space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope<'a> {
    /// Conversation and tone: product, user and agent.
    Conversation { agent: &'a str },
    /// Work rules: product, user and project. Every agent of the project reads
    /// and writes this one stream.
    Project { project: &'a str },
    /// How often anyone reaches out first: product and user.
    Contact,
    /// Closeness and address: product, user, observer and target. The target
    /// may be another agent.
    Relation { observer: &'a str, target: &'a str },
    /// One space of Clotho. A slow or stopped space holds back no other one.
    Space { space: &'a str },
}

impl Scope<'_> {
    /// The seat owner of this stream. `None` for an empty name or an agent
    /// whose ID could be taken for a shared stream.
    #[must_use]
    pub fn owner(self, product: &str, user: &str) -> Option<Owner> {
        let blank = |name: &str| name.trim().is_empty();
        let part = match self {
            Self::Conversation { agent } if agent.starts_with(SHARED) => return None,
            Self::Conversation { agent } => agent.to_owned(),
            Self::Project { project } if !blank(project) => format!("@project:{project}"),
            Self::Contact => "@contact".to_owned(),
            Self::Relation { observer, target } if !blank(observer) && !blank(target) => {
                // The length keeps `a:b` + `c` apart from `a` + `b:c`.
                format!("@relation:{}:{observer}:{target}", observer.len())
            }
            Self::Space { space } if !blank(space) => format!("@space:{space}"),
            _ => return None,
        };
        Owner::new(product, user, &part)
    }
}

/// The agent and the one it looks at, out of the owner of a relation.
#[cfg(any(feature = "projections", test))]
pub(crate) fn relation(agent: &str) -> Option<(&str, &str)> {
    let (len, pair) = agent.strip_prefix("@relation:")?.split_once(':')?;
    let (observer, rest) = pair.split_at_checked(len.parse().ok()?)?;
    Some((observer, rest.strip_prefix(':')?))
}

/// What kind of stream an owner names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Conversation,
    Project,
    Contact,
    Relation,
    Space,
}

impl StreamKind {
    /// `None` for a shared stream that this version does not know.
    #[must_use]
    pub fn of(owner: &Owner) -> Option<Self> {
        let agent = owner.agent();
        if !agent.starts_with(SHARED) {
            return Some(Self::Conversation);
        }
        if agent == "@contact" {
            return Some(Self::Contact);
        }
        [
            ("@project:", Self::Project),
            ("@relation:", Self::Relation),
            ("@space:", Self::Space),
        ]
        .into_iter()
        .find_map(|(prefix, kind)| agent.starts_with(prefix).then_some(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scope_has_a_stream_of_its_own() {
        let scopes = [
            (
                Scope::Conversation { agent: "mara" },
                StreamKind::Conversation,
            ),
            (Scope::Project { project: "mara" }, StreamKind::Project),
            (Scope::Project { project: "other" }, StreamKind::Project),
            (Scope::Contact, StreamKind::Contact),
            (
                Scope::Relation {
                    observer: "a:b",
                    target: "c",
                },
                StreamKind::Relation,
            ),
            (
                Scope::Relation {
                    observer: "a",
                    target: "b:c",
                },
                StreamKind::Relation,
            ),
            (Scope::Space { space: "mara" }, StreamKind::Space),
        ];
        let owners: std::collections::BTreeSet<_> = scopes
            .iter()
            .map(|(scope, kind)| {
                let owner = scope.owner("app", "user").unwrap();
                if let Scope::Relation { observer, target } = scope {
                    assert_eq!(relation(owner.agent()), Some((*observer, *target)));
                }
                assert_eq!(StreamKind::of(&owner), Some(*kind));
                owner
            })
            .collect();
        assert_eq!(owners.len(), scopes.len());
    }

    #[test]
    fn an_agent_cannot_pose_as_a_shared_stream() {
        for agent in ["@project:x", "@contact", "@", ""] {
            assert_eq!(Scope::Conversation { agent }.owner("app", "user"), None);
        }
        assert_eq!(Scope::Project { project: " " }.owner("app", "user"), None);
    }
}
