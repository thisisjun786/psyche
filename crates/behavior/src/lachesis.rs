// SPDX-License-Identifier: AGPL-3.0-only
//! Lachesis assembled for one conversation. A core picks the parts, and gets
//! one place that hears each message, learns after a turn and speaks.
use crate::{
    contacts::{Commitments, Policy, Room},
    habits::{Corrections, Habits, Reach, Tone},
    host::{Conversation, Host, Judges, Store},
    parts::Parts,
    persona::{Persona, Temper},
    voice::{Rules, Voice},
};
use psys_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs},
};
use psys_types::{Cancel, Note, SessionKey, SourceRef};
use std::sync::Arc;

/// Names the notes about mood, closeness and address.
pub const VOICE: &str = "pieria.voice";
/// Names the notes about the agent's own preferences and insights.
pub const SELF: &str = "pieria.self";

/// What a core lends the engine for one conversation.
#[derive(Clone)]
pub struct Core {
    pub store: Store,
    pub host: Arc<dyn Host>,
    pub talk: Arc<dyn Conversation>,
    pub judges: Arc<dyn Judges>,
    pub key: SessionKey,
    /// The core's name for the place of this conversation, if its reports should
    /// come back there. See [`Room::with_origin`].
    pub origin: Option<String>,
}

/// The product's choices for one agent.
#[derive(Clone, Debug)]
pub struct Settings {
    pub parts: Parts,
    pub reach: Reach,
    /// Separate cases before a correction becomes a proposal. `None` keeps no
    /// corrections, whatever else is on.
    pub repetitions: Option<usize>,
    /// Without limits the agent makes no contact of its own.
    pub contacts: Option<Policy>,
    pub temper: Temper,
}

/// The parts that are on. Each keeps its own records in the core's seat.
#[derive(Clone)]
pub struct Lachesis {
    pub habits: Option<Arc<Habits>>,
    pub room: Option<Arc<Room>>,
    pub persona: Option<Arc<Persona>>,
    key: SessionKey,
}

impl Lachesis {
    pub fn new(core: Core, settings: Settings) -> Self {
        let Core {
            store,
            host,
            talk,
            judges,
            key,
            origin,
        } = core;
        let Settings {
            parts,
            reach,
            repetitions,
            contacts,
            temper,
        } = settings;
        let agent = reach.agent.clone();
        let repetitions = repetitions.filter(|_| parts.rules_and_intervention);
        let habits = repetitions.map(|repetitions| {
            let habits = Habits::new(
                store.clone(),
                host.clone(),
                talk.clone(),
                judges.clone(),
                key.clone(),
                repetitions,
            );
            Arc::new(habits.with_reach(reach))
        });
        let own = parts.self_preference_and_growth || parts.mood_and_closeness;
        let persona = own.then(|| {
            let persona = Persona::new(
                store.clone(),
                host.clone(),
                talk.clone(),
                judges.clone(),
                key.clone(),
                &agent,
                (parts, temper),
            );
            Arc::new(persona.with_rules(habits.clone()))
        });
        let contacts = contacts.filter(|_| parts.rules_and_intervention);
        let room = contacts.map(|policy| {
            let room = Room::new(store, host, talk, judges, key.clone(), policy);
            Arc::new(room.with_agent(agent).with_origin(origin))
        });
        Self {
            habits,
            room,
            persona,
            key,
        }
    }

    pub async fn open(&self) -> Result<(), &'static str> {
        if let Some(habits) = &self.habits {
            habits.open().await?;
        }
        if let Some(room) = &self.room {
            room.open().await?;
        }
        if let Some(persona) = &self.persona {
            persona.open().await?;
        }
        Ok(())
    }

    /// Read the person's message before the model does. Returns whether it
    /// changed a rule.
    pub async fn heard(&self, source: &SourceRef, words: &str) -> Result<bool, &'static str> {
        if let Some(persona) = &self.persona {
            persona.heard(source, words).await?;
        }
        match &self.habits {
            Some(habits) => habits.hear(source.clone(), words).await,
            None => Ok(false),
        }
    }

    /// Learn in the background after a turn. Returns whether the agent turned
    /// out to have promised something that is booked now.
    pub async fn after_turn(&self, cancel: &Cancel) -> Result<bool, &'static str> {
        if let Some(habits) = &self.habits {
            habits.after_turn(cancel).await?;
        }
        if let Some(persona) = &self.persona {
            persona.after_turn(cancel).await?;
        }
        match &self.room {
            Some(room) => room.after_turn(cancel).await,
            None => Ok(false),
        }
    }

    /// Everything that work may read.
    pub async fn rules(&self) -> Result<Rules, String> {
        let mut notes = vec![];
        if let Some(persona) = &self.persona {
            notes.extend(persona.rules().await?.into_notes());
        }
        if let Some(habits) = &self.habits {
            notes.extend(habits.rules().await?.into_notes());
        }
        Ok(Rules::new(notes))
    }

    /// The person's rules for the work, for whoever does a part of it. What the
    /// agent likes, asks and was hinted at is its own.
    pub async fn held(&self) -> Result<Rules, String> {
        match &self.habits {
            Some(habits) => habits.held().await,
            None => Ok(Rules::default()),
        }
    }

    /// The rules that the person approved, for a look at an answer that is out.
    pub async fn approved(&self) -> Result<Vec<Note>, String> {
        match &self.habits {
            Some(habits) => habits.approved().await,
            None => Ok(vec![]),
        }
    }

    /// The agent's one voice, for a conversation, a space or a notification.
    pub async fn voice(&self) -> Result<Voice, String> {
        let mut voice = Voice::default();
        if let Some(persona) = &self.persona {
            voice = voice.and(persona.voice().await?);
        }
        if let Some(habits) = &self.habits {
            // The person's own rules have the last word.
            voice = voice.and(habits.voice().await?);
        }
        Ok(voice)
    }

    /// Register the notes of every part that is on. A run that only works
    /// passes `talks: false`. It keeps the tone the person asked for and never
    /// hears of mood or closeness.
    pub fn register(&self, plugs: &mut Plugs, talks: bool) {
        if let Some(persona) = &self.persona {
            plugs.heard.push(Box::new(Own {
                persona: persona.clone(),
                key: self.key.clone(),
            }));
        }
        if let Some(habits) = &self.habits {
            plugs.heard.push(Box::new(Corrections(habits.clone())));
        }
        if let Some(room) = &self.room {
            plugs.heard.push(Box::new(Commitments(room.clone())));
        }
        if let Some(persona) = self.persona.clone().filter(|_| talks) {
            plugs.heard.push(Box::new(Manner {
                persona,
                key: self.key.clone(),
            }));
        }
        // The person's own rules have the last word, and a core keeps them
        // where mood has to make room.
        if let Some(habits) = &self.habits {
            plugs.heard.push(Box::new(Tone(habits.clone())));
        }
    }
}

struct Own {
    persona: Arc<Persona>,
    key: SessionKey,
}

impl Plug<Heard> for Own {
    fn name(&self) -> &str {
        SELF
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if input.owner != self.key.owner || input.session != self.key.name {
                return Ok(vec![]);
            }
            let rules = self.persona.rules().await.map_err(PlugError)?;
            Ok(rules.into_notes())
        })
    }
}

/// How the agent speaks, beside each of the person's messages. A delegated
/// worker hears nothing of it.
struct Manner {
    persona: Arc<Persona>,
    key: SessionKey,
}

impl Plug<Heard> for Manner {
    fn name(&self) -> &str {
        VOICE
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let Self { persona, key } = self;
            if input.owner != key.owner || input.session != key.name {
                return Ok(vec![]);
            }
            // A correction in this very message already holds for its answer.
            if let Some(source) = persona.beside().map_err(PlugError)?
                && let Err(cause) = persona.heard(&source, &input.words).await
            {
                return Err(PlugError(cause.into()));
            }
            let voice = persona.voice().await.map_err(PlugError)?;
            Ok(voice.into_notes())
        })
    }
}
