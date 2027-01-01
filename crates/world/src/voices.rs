// SPDX-License-Identifier: AGPL-3.0-only
//! The port through which a scene hears who its people are. Clotho keeps no persona: how someone
//! thinks, sounds and stands toward another belongs to Lachesis, and what they remember to
//! Atropos. The core connects both here. A scene reads once before its first line and tells
//! once how it ended.
use crate::{life::ledger::AgentId, space::Reality};
use psys_outlets::{BoxFuture, commit::Commit, outlets::SourceRef, run::WorkerError};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// One gathering of agents in one space, from its first line to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scene {
    /// Stable across restarts.
    pub id: String,
    pub space: String,
    pub reality: Reality,
    pub agents: Vec<AgentId>,
}

/// How one agent is in this scene. Nothing here is a fact about work or a permission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voice {
    pub agent: AgentId,
    /// Who they are and how they look at things. The only part a real space is given.
    pub perspective: String,
    /// How they sound. It shows in a fictional space only.
    pub tone: String,
    /// Where they stand with the others in the scene. It shows in a fictional space only, but
    /// for [`Toward::at_work`].
    pub toward: BTreeMap<AgentId, Toward>,
    /// What can be withdrawn of the perspective. Once one of these is, the voice is read again.
    pub sources: Vec<SourceRef>,
    /// The same for the tone and for where they stand. Like those, it never reaches a real
    /// space: work does not rest on how someone felt.
    pub feelings: Vec<SourceRef>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toward {
    pub closeness: Option<String>,
    /// How they have spoken to them until now, described and never quoted.
    pub spoke: Option<String>,
    /// How to talk with them while working together, if they have grown familiar. It may shape
    /// the wording of a turn in a real space, and nothing that weighs, writes or decides.
    /// It tells nothing of what made them familiar.
    pub at_work: Option<String>,
}

/// What a finished scene hands back. Lachesis and Atropos decide what becomes of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub scene: Scene,
    /// The record that ended it. It keeps the mark of its space.
    pub record: SourceRef,
    /// What happened, as everyone there would tell it. Absent when no account was usable.
    pub what: Option<String>,
    pub spoke: Vec<Spoke>,
    pub took: Vec<Took>,
    /// They talked with each other turn by turn. A passing exchange and the end of a room's
    /// matter are not held, and change nobody.
    pub held: bool,
}

/// What one says a scene showed them about themselves. A report as well, in their own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Took {
    pub agent: AgentId,
    pub text: String,
}

/// How one spoke to another by the end. A report about the scene, never a change by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spoke {
    pub from: AgentId,
    pub toward: AgentId,
    pub how: String,
}

pub trait Voices: Send + Sync {
    /// Called once for a scene, before anyone speaks. A restart in the middle reads again, and
    /// so does a withdrawal of something a voice names in its `sources`.
    /// Someone who is left out has only their name.
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>>;

    /// Called once the end of a scene is committed. After a restart the last scene is told
    /// again under the same `scene.id`, so take each id once.
    fn ended<'a>(&'a self, ended: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>>;
}

/// The voices of the scene that a worker is in.
#[derive(Default)]
pub(crate) struct Voicing {
    voices: Option<Arc<dyn Voices>>,
    scene: Mutex<Option<(Scene, Arc<Vec<Voice>>)>>,
    told: Mutex<BTreeSet<String>>,
}

fn held<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Voicing {
    pub(crate) fn from(voices: Arc<dyn Voices>) -> Self {
        Self {
            voices: Some(voices),
            ..Self::default()
        }
    }

    /// The voices of `scene`, read when it begins and kept until another one does. None of them
    /// rests on anything that was withdrawn, also when that happens in the middle.
    pub(crate) async fn begin(
        &self,
        scene: &Scene,
        seat: &dyn Commit,
    ) -> Result<Arc<Vec<Voice>>, WorkerError> {
        let fallen = async |voices: &[Voice]| {
            let sources: Vec<_> = (voices.iter())
                .flat_map(|v| v.sources.iter().chain(&v.feelings).cloned())
                .collect();
            if sources.is_empty() {
                return Ok(sources);
            }
            seat.fallen(&sources).await.map_err(|e| WorkerError(e.0))
        };
        let kept = held(&self.scene)
            .as_ref()
            .filter(|(of, _)| of == scene)
            .map(|(_, voices)| voices.clone());
        if let Some(voices) = kept
            && fallen(&voices).await?.is_empty()
        {
            return Ok(voices);
        }
        let mut read = match &self.voices {
            Some(voices) => voices.read(scene).await?,
            None => Vec::new(),
        };
        read.retain(|voice| scene.agents.contains(&voice.agent));
        let gone = fallen(&read).await?;
        // Whoever lost a feeling keeps who they are.
        for voice in &mut read {
            if voice.feelings.iter().any(|source| gone.contains(source)) {
                voice.tone.clear();
                voice.toward.clear();
                voice.feelings.clear();
            }
        }
        read.retain(|voice| !voice.sources.iter().any(|source| gone.contains(source)));
        let read = Arc::new(read);
        *held(&self.scene) = Some((scene.clone(), read.clone()));
        Ok(read)
    }

    /// Tells how a scene ended, unless it was told already. After a failure it is told again.
    pub(crate) async fn end(&self, ended: &Ended) -> Result<(), WorkerError> {
        let Some(voices) = &self.voices else {
            return Ok(());
        };
        let known = held(&self.told).contains(&ended.scene.id);
        if !known {
            voices.ended(ended).await?;
            held(&self.told).insert(ended.scene.id.clone());
        }
        Ok(())
    }
}

/// What a request in one's own mind is made of besides the records: how the people of the scene
/// are, and what each brings along from outside.
#[derive(Clone, Debug, Default)]
pub(crate) struct Minds {
    pub voices: Arc<Vec<Voice>>,
    pub remembered: Vec<(AgentId, String)>,
}

impl Minds {
    /// What a step that asks with these voices rests on besides the records: everything a
    /// space of this reality is shown of them, and nothing else.
    pub(crate) fn sources(voices: &[Voice], reality: Reality) -> impl Iterator<Item = SourceRef> {
        voices.iter().flat_map(move |voice| {
            let feelings = (reality == Reality::Fiction).then_some(&voice.feelings);
            (voice.sources.iter())
                .chain(feelings.into_iter().flatten())
                .cloned()
        })
    }

    pub(crate) fn voice(&self, agent: &str) -> Option<&Voice> {
        self.voices.iter().find(|voice| voice.agent == agent)
    }

    pub(crate) fn toward(&self, from: &str, to: &str) -> Option<&Toward> {
        self.voice(from)?.toward.get(to)
    }
}
