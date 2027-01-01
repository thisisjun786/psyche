// SPDX-License-Identifier: AGPL-3.0-only
//! Who the agents of a core are, for every place where more than one of them speaks. A scene
//! asks here once when it begins, and says here once how its people spoke when it ended. There
//! is no other source: what a product or a file says about an agent is only where it starts.
//!
//! It reads the views of the ledger, so that what an agent became in conversation and what the
//! people of a scene see of it are the same rows.
use crate::{
    host::{Host, Store},
    log::{ATTEMPTS, BUSY, Log, Row, UNAVAILABLE, record},
};
use psys_outlets::{
    canon::{Address, Band, Basis, Event, Register, Shade},
    conduct::{self, Initial, Parts, Streams},
    projection::{self, ProjectionStore, Way},
    stream::{EngineId, Scope},
};
use psys_types::{Owner, SourceRef};
use std::{collections::BTreeMap, sync::Arc};

/// Where one agent starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    pub initial: Initial,
    /// Where it stands with another agent at first, in words.
    pub toward: BTreeMap<String, String>,
}

/// One agent in one scene.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub agent: String,
    /// Who it is and how it looks at things. Work may hear this part, and no other.
    pub perspective: String,
    /// What can be withdrawn of the perspective.
    pub sources: Vec<SourceRef>,
    /// How it sounds now, with its mood.
    pub tone: String,
    pub toward: BTreeMap<String, Stance>,
    /// What can be withdrawn of the tone and the stances.
    pub feelings: Vec<SourceRef>,
}

/// Where one agent stands with another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stance {
    pub closeness: Option<String>,
    /// How it has spoken to the other until now.
    pub spoke: Option<String>,
}

/// The agents of one product and person.
pub struct People {
    store: Store,
    host: Arc<dyn Host>,
    views: Arc<dyn ProjectionStore>,
    /// Any owner of the product and the person.
    home: Owner,
    parts: Parts,
    people: BTreeMap<String, Person>,
    /// Agents whose own records stand under another name.
    names: BTreeMap<String, String>,
}

impl People {
    /// `views` are those of Lachesis.
    pub fn new(
        store: Store,
        host: Arc<dyn Host>,
        views: Arc<dyn ProjectionStore>,
        home: Owner,
        parts: Parts,
        people: BTreeMap<String, Person>,
    ) -> Self {
        debug_assert_eq!(views.engine(), EngineId::Lachesis);
        Self {
            store,
            host,
            views,
            home,
            parts,
            people,
            names: BTreeMap::new(),
        }
    }

    /// `agent` keeps its own records under `name`.
    #[must_use]
    pub fn known_as(mut self, agent: &str, name: &str) -> Self {
        if agent != name {
            self.names.insert(agent.into(), name.into());
        }
        self
    }

    fn name<'a>(&'a self, agent: &'a str) -> &'a str {
        self.names.get(agent).map_or(agent, String::as_str)
    }

    fn owner(&self, scope: Scope<'_>) -> Result<Owner, &'static str> {
        let owner = scope.owner(self.home.product(), self.home.person());
        owner.ok_or("Nobody can have this name.")
    }

    fn relation(&self, from: &str, toward: &str) -> Result<Owner, &'static str> {
        self.owner(Scope::Relation {
            observer: self.name(from),
            target: self.name(toward),
        })
    }

    async fn sync(&self, owner: &Owner) -> Result<(), &'static str> {
        let done = projection::sync(self.store.seat(), self.views.as_ref(), owner).await;
        done.map(drop).map_err(|_| UNAVAILABLE)
    }

    /// Everyone of these whom anything is known about. Nobody is made up.
    pub async fn present(&self, agents: &[String]) -> Result<Vec<Presence>, &'static str> {
        let mut found = Vec::new();
        for agent in agents {
            let one = self.one(agent, agents).await?;
            let nobody = Presence {
                agent: agent.clone(),
                ..Presence::default()
            };
            if one != nobody {
                found.push(one);
            }
        }
        Ok(found)
    }

    async fn one(&self, agent: &str, scene: &[String]) -> Result<Presence, &'static str> {
        let nothing = Person::default();
        let person = self.people.get(agent).unwrap_or(&nothing);
        let own = self.owner(Scope::Conversation {
            agent: self.name(agent),
        })?;
        // Toward the person. Only the mood is the agent's own, whoever it speaks with.
        let near = self.owner(Scope::Relation {
            observer: self.name(agent),
            target: self.home.person(),
        })?;
        self.sync(&own).await?;
        let now = self.host.now();
        let streams = Streams {
            conversation: &own,
            project: None,
            relation: &near,
        };
        let parts = Parts {
            rules: false,
            ..self.parts
        };
        let read = conduct::conduct(self.views.as_ref(), parts, &person.initial, streams, now);
        let (rules, voice) = read.await.map_err(|_| UNAVAILABLE)?;

        let mut presence = Presence {
            agent: agent.into(),
            ..Presence::default()
        };
        let mut perspective: Vec<String> = voice.personality.into_iter().collect();
        let shown = |text: &str| self.host.permitted(text).as_deref() == Some(text);
        let liked = rules.preferences().values();
        let learned = rules.insights().iter();
        let own_words: Vec<_> = liked.chain(learned).filter(|text| shown(text)).collect();
        if !own_words.is_empty() {
            perspective.push("What you like and have learned yourself:".into());
            perspective.extend(own_words.into_iter().map(|text| format!("- {text}")));
        }
        presence.perspective = perspective.join("\n");
        if self.parts.growth {
            let rows = projection::persona(self.views.as_ref(), &own).await;
            let rows = rows.map_err(|_| UNAVAILABLE)?;
            // These keys end with the number of their record.
            presence.sources = (rows.keys())
                .filter_map(|key| {
                    let of = [projection::OWN, projection::INSIGHT];
                    let seq = of.iter().find_map(|prefix| key.strip_prefix(prefix))?;
                    seq.parse().ok().map(record)
                })
                .collect();
        }
        let mut tone: Vec<String> = voice.tone.into_iter().collect();
        tone.extend(voice.mood.map(feels));
        presence.tone = tone.join(" ");

        for other in scene.iter().filter(|other| *other != agent) {
            let start = person.toward.get(other).cloned();
            let mut stance = Stance {
                closeness: start.filter(|text| !text.trim().is_empty()),
                spoke: None,
            };
            if self.parts.feelings {
                let relation = self.relation(agent, other)?;
                let way = self.way(&relation).await?;
                let views = self.views.as_ref();
                let closeness = projection::closeness(views, &relation, now).await;
                let address = projection::address(views, &relation).await;
                let (closeness, address) = closeness
                    .and_then(|closeness| Ok((closeness, address?)))
                    .map_err(|_| UNAVAILABLE)?;
                // What the two became since wins over where they started.
                stance.closeness = stands(closeness.band())
                    .map(String::from)
                    .or(stance.closeness);
                let spoke = [
                    way.as_ref().map(|way| way.text.clone()),
                    address.register.map(|register| {
                        String::from(match register {
                            Register::Casual => "Casually.",
                            Register::Polite => "Politely.",
                        })
                    }),
                ];
                let spoke: Vec<_> = spoke.into_iter().flatten().collect();
                stance.spoke = (!spoke.is_empty()).then(|| spoke.join(" "));
                if let Some(way) = way {
                    presence.feelings.push(record(way.record));
                    presence.feelings.extend(way.basis.iter().map(source));
                }
            }
            if stance != Stance::default() {
                presence.toward.insert(other.clone(), stance);
            }
        }
        Ok(presence)
    }

    /// How the two speak, unless the scene it came from was forgotten. Then the way before it
    /// holds again.
    async fn way(&self, relation: &Owner) -> Result<Option<Way>, &'static str> {
        loop {
            self.sync(relation).await?;
            let address = projection::address(self.views.as_ref(), relation).await;
            let Some(way) = address.map_err(|_| UNAVAILABLE)?.way else {
                return Ok(None);
            };
            let basis: Vec<_> = way.basis.iter().map(source).collect();
            let fallen = self.store.seat().fallen(&basis).await;
            if fallen.map_err(|_| UNAVAILABLE)?.is_empty() {
                return Ok(Some(way));
            }
            self.store.retire(way.record).await?;
        }
    }

    /// Hear how one agent had come to speak to another by the end of a scene. `scene` is the
    /// record that ended it, and a scene that is told twice counts once.
    pub async fn spoke(
        &self,
        scene: &SourceRef,
        from: &str,
        toward: &str,
        how: &str,
    ) -> Result<(), &'static str> {
        if !self.parts.feelings || how.trim().is_empty() || from == toward {
            return Ok(());
        }
        let log = Log {
            store: self.store.clone(),
            host: self.host.clone(),
            owner: self.relation(from, toward)?,
        };
        log.start().await?;
        let basis = vec![Basis::from(scene)];
        let address = Event::Address(Address {
            way: Some(how.into()),
            basis: basis.clone(),
            ..Address::default()
        });
        for _ in 0..ATTEMPTS {
            let rows = log.read().await?;
            let told = rows.rows.iter().any(|row| {
                let event = Event::read(&row.proposal.kind, &row.proposal.body);
                matches!(event, Some(Ok(Event::Address(old))) if old.basis == basis)
            });
            // Only a hint led to it: the scene belongs to Clotho.
            if told
                || log
                    .append(rows.latest, vec![Row::event(&address)])
                    .await?
                    .is_some()
            {
                return Ok(());
            }
        }
        Err(BUSY)
    }
}

fn source(basis: &Basis) -> SourceRef {
    SourceRef {
        id: basis.id.clone(),
        revision: basis.revision,
    }
}

fn feels((shade, strong): (Shade, bool)) -> String {
    let shade = match shade {
        Shade::Glad => "glad",
        Shade::Low => "low",
        Shade::Tense => "tense",
        Shade::Concerned => "concerned",
    };
    let much = if strong { "Clearly" } else { "A little" };
    format!("{much} {shade} today.")
}

fn stands(band: Band) -> Option<&'static str> {
    match band {
        Band::Strained => Some("Things are strained between you."),
        Band::New => None,
        Band::Familiar => Some("You know each other well by now."),
        Band::Close => Some("You are close."),
    }
}
