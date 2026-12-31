// SPDX-License-Identifier: AGPL-3.0-only
//! Who the people of a space are, for as long as Lachesis does not say it itself. The person's
//! own words in cradle.json are where everyone starts, and what committed meetings report about
//! how two of them speak now comes on top. Clotho keeps neither.
use psys_outlets::{
    BoxFuture, Owner,
    commit::{Commit, Record},
    outlets::SourceRef,
    run::WorkerError,
};
use psys_world::{Ended, Scene, Toward, Voice, Voices};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
};

/// How someone starts out.
#[derive(Clone, Debug, Default)]
pub(super) struct First {
    pub agent: String,
    pub perspective: String,
    pub tone: String,
    pub closeness: BTreeMap<String, String>,
}

/// The record that says it, and how one speaks to the other since.
type Ways = BTreeMap<(String, String), (u64, String)>;

pub(super) struct Settled {
    people: Vec<First>,
    world: Owner,
    seat: Arc<dyn Commit>,
    ways: Mutex<Option<Ways>>,
}

impl Settled {
    /// Someone described more than once is as the last description says.
    pub fn new(described: Vec<First>, world: Owner, seat: Arc<dyn Commit>) -> Self {
        let mut people = Vec::<First>::new();
        for one in described {
            match people.iter_mut().find(|known| known.agent == one.agent) {
                Some(known) => {
                    known.perspective = one.perspective;
                    known.tone = one.tone;
                    known.closeness.extend(one.closeness);
                }
                None => people.push(one),
            }
        }
        Self {
            people,
            world,
            seat,
            ways: Mutex::default(),
        }
    }

    /// What finished meetings reported, read once and then kept up by [`Voices::ended`]. A
    /// record that was withdrawn since takes its words along.
    async fn ways(&self, scene: &Scene) -> Result<Ways, WorkerError> {
        let kept = self.held().clone();
        if let Some(kept) = kept {
            let of = |(from, _): &(String, String)| scene.agents.contains(from);
            let used = kept.iter().filter(|(pair, _)| of(pair));
            let used: BTreeSet<_> = used.map(|(_, (seq, _))| *seq).collect();
            let mut stands = true;
            for seq in used {
                let page = self.page(seq.saturating_sub(1), 1).await?;
                stands &= page.first().is_some_and(|record| record.seq == seq);
            }
            if stands {
                return Ok(kept);
            }
        }
        let mut ways = Ways::new();
        let mut after = 0;
        while let Some(last) = {
            let page = self.page(after, 1024).await?;
            ways.extend(page.iter().filter_map(Ended::of).flat_map(reported));
            page.last().map(|record| record.seq)
        } {
            after = last;
        }
        *self.held() = Some(ways.clone());
        Ok(ways)
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<Ways>> {
        self.ways.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn page(&self, after: u64, limit: usize) -> Result<Vec<Record>, WorkerError> {
        let page = self.seat.read("world", &self.world, after, limit).await;
        page.map_err(|e| WorkerError(e.0))
    }
}

/// Who spoke how to whom by the end of a scene.
fn reported(ended: Ended) -> impl Iterator<Item = ((String, String), (u64, String))> {
    let seq = ended.record.id.strip_prefix("record:");
    let seq: Option<u64> = seq.and_then(|seq| seq.parse().ok());
    let spoke = ended.spoke.into_iter();
    spoke.filter_map(move |one| Some(((one.from, one.toward), (seq?, one.how))))
}

impl Voices for Settled {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        Box::pin(async move {
            let ways = self.ways(scene).await?;
            let present = self
                .people
                .iter()
                .filter(|p| scene.agents.contains(&p.agent));
            Ok(present
                .map(|person| {
                    let mut toward = BTreeMap::<String, Toward>::new();
                    let mut sources = vec![];
                    for (other, closeness) in &person.closeness {
                        let other = toward.entry(other.clone()).or_default();
                        other.closeness = Some(closeness.clone());
                    }
                    for ((from, other), (seq, spoke)) in &ways {
                        if *from == person.agent {
                            let other = toward.entry(other.clone()).or_default();
                            other.spoke = Some(spoke.clone());
                            sources.push(SourceRef {
                                id: format!("record:{seq}"),
                                revision: 1,
                            });
                        }
                    }
                    Voice {
                        agent: person.agent.clone(),
                        perspective: person.perspective.clone(),
                        tone: person.tone.clone(),
                        toward,
                        sources,
                    }
                })
                .collect())
        })
    }

    fn ended<'a>(&'a self, ended: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        Box::pin(async move {
            // While nothing was read yet, the first scene finds this record in its place.
            if let Some(ways) = self.held().as_mut() {
                ways.extend(reported(ended.clone()));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::commit::RecordReader;
    use psys_outlets::{
        At, Json,
        commit::{Claimed, Proposal, Step, StepKey},
    };
    use psys_runtime::drive::seat::FileSeat;
    use psys_world::{Spoke, space::Reality};
    use serde_json::json;

    fn scene(agents: &[&str]) -> Scene {
        Scene {
            id: "scene".into(),
            space: "village".into(),
            reality: Reality::Fiction,
            agents: agents.iter().map(|agent| (*agent).into()).collect(),
        }
    }

    /// Commits how `a` spoke to `b` by the end of a meeting. Old records call it a manner.
    async fn close(seat: &FileSeat, world: &Owner, at: u64, field: &str, how: &str) -> u64 {
        let mut side = json!({"agent":"a","told":[],"heard":[],"matters":[]});
        side[field] = json!(how);
        let body = json!({"v":2,"kind":"close","meeting":format!("meet/{at}/a+b"),"at":at,
            "until":at,"ending":"left","what":null,"agreed":[],"sides":[side]});
        let step = Step {
            engine: "world".into(),
            owner: world.clone(),
            key: StepKey(at.to_string()),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step, At(at), 100, 3).await.unwrap() else {
            panic!("expected a claim");
        };
        let proposal = Proposal {
            kind: "life_close".into(),
            at: At(at),
            body: Json(body.to_string()),
            made_from: vec![SourceRef {
                id: how.into(),
                revision: 1,
            }],
        };
        seat.commit(claim, vec![proposal]).await.unwrap();
        let rows = seat.read("world", world, 0, 100).await.unwrap();
        rows.last().unwrap().seq
    }

    #[tokio::test]
    async fn everyone_starts_as_described_and_speaks_as_the_last_meeting_left_them() {
        let dir = tempfile::tempdir().unwrap();
        let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
        seat.start("world").await.unwrap();
        let world = Owner::new("psyche", "local", "world").unwrap();
        let first = |perspective: &str, closeness: &str| First {
            agent: "a".into(),
            perspective: perspective.into(),
            tone: "Plain.".into(),
            closeness: [(closeness.to_owned(), "Old friends.".to_owned())].into(),
        };
        let people = vec![first("Gardener.", "b"), first("Retired gardener.", "c")];
        let settled = Settled::new(people, world.clone(), seat.clone());
        let read = async |agents: &[&str]| settled.read(&scene(agents)).await.unwrap();
        let [a] = read(&["a", "b"]).await.try_into().unwrap();
        assert_eq!((&*a.perspective, &*a.tone), ("Retired gardener.", "Plain."));
        assert_eq!(a.toward["b"].closeness.as_deref(), Some("Old friends."));
        assert_eq!(a.toward["b"].spoke, None);
        assert_eq!(a.toward.len(), 2);
        assert!(read(&["b"]).await.is_empty(), "nobody described b");

        // A record from before the port, read by the next process.
        close(&seat, &world, 1, "manner", "First names.").await;
        let settled = Settled::new(vec![first("Gardener.", "b")], world.clone(), seat.clone());
        let spoke = async || {
            let [a] = settled
                .read(&scene(&["a", "b"]))
                .await
                .unwrap()
                .try_into()
                .unwrap();
            a.toward["b"].spoke.clone()
        };
        assert_eq!(spoke().await.as_deref(), Some("First names."));

        // The end of a scene is told once, and the next one hears of it.
        let seq = close(&seat, &world, 2, "spoke", "Nicknames.").await;
        assert_eq!(
            spoke().await.as_deref(),
            Some("First names."),
            "not told yet"
        );
        let ended = Ended {
            scene: scene(&["a", "b"]),
            record: SourceRef {
                id: format!("record:{seq}"),
                revision: 1,
            },
            what: None,
            spoke: vec![Spoke {
                from: "a".into(),
                toward: "b".into(),
                how: "Nicknames.".into(),
            }],
        };
        settled.ended(&ended).await.unwrap();
        assert_eq!(spoke().await.as_deref(), Some("Nicknames."));

        // Whatever a withdrawn record said is gone, and what it had replaced is back.
        seat.withdraw("Nicknames.").unwrap();
        assert_eq!(spoke().await.as_deref(), Some("First names."));
    }
}
