// SPDX-License-Identifier: AGPL-3.0-only
//! The one place where a space hears who its people are. Lachesis answers. This module only
//! gathers where each of them starts and carries the answer to Clotho.
use super::{Product, host::Desk};
use crate::views::Views;
use psys_behavior::{
    host::{Host, Judges, Store},
    people::{Lived, People, Person, Presence},
};
use psys_kit::{exclusions::Exclusions, judgments::Judge};
use psys_outlets::{BoxFuture, Owner, conduct::Parts, run::WorkerError, seat::SessionSeat};
use psys_types::Cancel;
use psys_world::{Ended, Scene, Toward, Voice, Voices, space::Reality};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::OnceCell;

/// Everyone the product declares, with the ledger that holds what became of them.
#[derive(Clone)]
pub(crate) struct Cast {
    seat: Arc<dyn SessionSeat>,
    host: Arc<dyn Host>,
    views: Views,
    home: Owner,
    /// The name under which the agent in conversation keeps its records.
    own: String,
    parts: Parts,
    declared: BTreeMap<String, Person>,
    /// Who weighs what a talk did to them. Without one it changes nobody.
    judges: Option<Arc<dyn Judges>>,
    /// Who says whether a talk has come to its end. The background model never does.
    adviser: Option<Judge>,
}

impl Cast {
    /// Without `lachesis` everyone stays where they start, and nothing is recorded.
    pub fn new(
        product: &Product,
        lachesis: bool,
        seat: Arc<dyn SessionSeat>,
        exclusions: Exclusions,
        views: Views,
    ) -> Result<Self, crate::program::Failure> {
        let parts = product.parts(false)?;
        Ok(Self {
            seat,
            host: Arc::new(Desk(exclusions)),
            views,
            home: product.owner.clone(),
            own: product.behaves().agent().into(),
            parts: Parts {
                rules: false,
                growth: lachesis && parts.self_preference_and_growth,
                feelings: lachesis && parts.mood_and_closeness,
            },
            declared: product.people.clone(),
            judges: None,
            adviser: None,
        })
    }

    #[must_use]
    pub fn judged_by(mut self, judges: Arc<dyn Judges>) -> Self {
        self.judges = Some(judges);
        self
    }

    #[must_use]
    pub fn advised_by(mut self, adviser: Option<Judge>) -> Self {
        self.adviser = adviser;
        self
    }

    /// A product that declares nobody, with every part on.
    #[cfg(test)]
    pub fn bare(seat: Arc<dyn SessionSeat>, home: &Owner) -> Self {
        Self {
            seat,
            host: Arc::new(tests::Plain),
            views: Views::memory(),
            own: home.agent().into(),
            home: home.clone(),
            parts: Parts {
                rules: false,
                growth: true,
                feelings: true,
            },
            declared: BTreeMap::new(),
            judges: None,
            adviser: None,
        }
    }

    /// What the product calls each of its people.
    pub fn names(&self) -> BTreeMap<String, String> {
        let named = self.declared.iter().filter_map(|(id, person)| {
            let name = person.initial.name.trim();
            (!name.is_empty()).then(|| (id.clone(), name.to_owned()))
        });
        named.collect()
    }

    /// Who tells a shared room whether someone has something to add.
    pub fn chair(&self, space: &str) -> Option<super::floor::Chair> {
        let (judges, adviser) = (self.judges.clone(), self.adviser.clone());
        if judges.is_none() && adviser.is_none() {
            return None;
        }
        let space = space.into();
        Some(super::floor::Chair {
            space,
            judges,
            adviser,
        })
    }

    /// Whether the product itself says who this is.
    pub fn declares(&self, agent: &str) -> bool {
        let known = self.declared.get(agent);
        known.is_some_and(|known| !known.initial.personality.trim().is_empty())
    }

    /// What a file says about somebody counts only where the product says nothing.
    fn starts(&self, seeds: BTreeMap<String, Person>) -> BTreeMap<String, Person> {
        let mut starts = self.declared.clone();
        for (agent, seed) in seeds {
            let known = starts.entry(agent).or_default();
            let fill = |own: &mut String, seed: String| {
                if own.trim().is_empty() {
                    *own = seed;
                }
            };
            fill(&mut known.initial.name, seed.initial.name);
            fill(&mut known.initial.personality, seed.initial.personality);
            fill(&mut known.initial.tone, seed.initial.tone);
            for (topic, text) in seed.initial.preferences {
                known.initial.preferences.entry(topic).or_insert(text);
            }
            known.toward.extend(seed.toward);
        }
        starts
    }

    /// The voices of one space. `village` names the stream of a village whose talks were
    /// recorded before Lachesis heard of them.
    pub fn voices(&self, seeds: BTreeMap<String, Person>, village: Option<Owner>) -> Spoken {
        let people = People::new(
            Store::new(self.seat.clone()),
            self.host.clone(),
            self.views.lachesis.clone(),
            self.home.clone(),
            self.parts,
            self.starts(seeds),
        );
        let people = match &self.judges {
            Some(judges) => people.with_judges(judges.clone()),
            None => people,
        };
        Spoken {
            people: people.known_as(self.home.agent(), &self.own),
            seat: self.seat.clone(),
            village: village.filter(|_| self.parts.feelings),
            heard: OnceCell::new(),
        }
    }
}

pub(crate) struct Spoken {
    people: People,
    seat: Arc<dyn SessionSeat>,
    village: Option<Owner>,
    heard: OnceCell<()>,
}

fn failed(cause: &'static str) -> WorkerError {
    WorkerError(cause.into())
}

impl Spoken {
    /// Hear the last talk of every two that an earlier version never told. What was told since
    /// then is known by its record and counts once.
    async fn catch_up(&self) -> Result<(), WorkerError> {
        let Some(village) = &self.village else {
            return Ok(());
        };
        let mut last = BTreeMap::new();
        let mut after = 0;
        loop {
            let page = self.seat.read("world", village, after, 1024).await;
            let page = page.map_err(|e| WorkerError(e.0))?;
            let Some(end) = page.last().map(|record| record.seq) else {
                break;
            };
            after = end;
            for ended in page.iter().filter_map(Ended::of) {
                for one in ended.spoke {
                    last.insert((one.from, one.toward), (ended.record.clone(), one.how));
                }
            }
        }
        for ((from, toward), (scene, how)) in last {
            let told = self.people.spoke(&scene, &from, &toward, &how).await;
            told.map_err(failed)?;
        }
        Ok(())
    }
}

fn voice(one: Presence) -> Voice {
    let toward = one.toward.into_iter().map(|(other, stance)| {
        let toward = Toward {
            closeness: stance.closeness,
            spoke: stance.spoke,
            at_work: stance.at_work,
        };
        (other, toward)
    });
    Voice {
        agent: one.agent,
        perspective: one.perspective,
        tone: one.tone,
        toward: toward.collect(),
        sources: one.sources,
        feelings: one.feelings,
    }
}

impl Voices for Spoken {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        Box::pin(async move {
            self.heard.get_or_try_init(|| self.catch_up()).await?;
            let present = self.people.present(&scene.agents).await.map_err(failed)?;
            Ok(present.into_iter().map(voice).collect())
        })
    }

    fn ended<'a>(&'a self, ended: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        Box::pin(async move {
            // Nobody met anybody in what was only supposed.
            if ended.scene.reality == Reality::Hypothetical {
                return Ok(());
            }
            for one in &ended.spoke {
                let told = self
                    .people
                    .spoke(&ended.record, &one.from, &one.toward, &one.how);
                told.await.map_err(failed)?;
            }
            // Real work is no reason to become somebody else.
            let fiction = ended.scene.reality == Reality::Fiction;
            if let Some(what) = ended.what.as_ref().filter(|_| ended.held && fiction) {
                let took = ended.took.iter();
                let took: Vec<_> = took
                    .map(|one| (one.agent.clone(), one.text.clone()))
                    .collect();
                let lived = Lived {
                    scene: &ended.record,
                    agents: &ended.scene.agents,
                    what,
                    took: &took,
                };
                let cancel = Cancel::default();
                self.people.lived(lived, &cancel).await.map_err(failed)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
