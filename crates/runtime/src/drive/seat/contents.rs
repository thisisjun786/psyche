// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::seat::contents::{self, Contents};

fn owner([product, person, agent]: &[String; 3]) -> Result<Owner, Unsure> {
    Owner::new(product, person, agent).ok_or_else(|| Unsure("an owner has no name".into()))
}

fn refs(list: &Sources) -> Vec<SourceRef> {
    let refs = list.iter().map(|(id, revision)| SourceRef {
        id: id.clone(),
        revision: *revision,
    });
    refs.collect()
}

impl State {
    fn contents(self) -> Result<Contents, Unsure> {
        let mut streaks = BTreeMap::new();
        for (name, engine) in &self.engines {
            for streak in engine.consecutive.iter().filter(|s| !s.keys.is_empty()) {
                streaks.insert((name.clone(), owner(&streak.owner)?), streak.keys.clone());
            }
        }
        let engine = |engine: Engine| contents::Engine {
            generation: engine.generation,
            running: engine.running,
        };
        let falls = (1..).zip(&self.withdrawals);
        let falls: BTreeMap<_, _> = falls
            .map(|(n, (id, revision))| (id, (n, *revision)))
            .collect();
        let mut sources = BTreeMap::new();
        for (id, revision) in self.sources {
            let fall = falls.get(&id);
            let (revision, fallen) = match (revision, fall) {
                (Some(revision), None) => (revision, None),
                (None, Some((place, revision))) => (*revision, Some(*place)),
                _ => return Err(Unsure("a withdrawal is not complete".into())),
            };
            sources.insert(id, contents::Source { revision, fallen });
        }
        let attempt = |a: &Attempt| {
            Ok(contents::Attempt {
                step: Step {
                    engine: a.work.engine.clone(),
                    owner: owner(&a.work.owner)?,
                    key: StepKey(a.work.key.clone()),
                    basis: refs(&a.work.basis),
                    seen: a.work.seen,
                },
                generation: a.generation,
                fence: a.fence,
                until: a.until,
                hold_ms: a.hold_ms,
                tries: a.tries,
            })
        };
        let completion = |c: &Completion| {
            Ok(contents::Completion {
                engine: c.work.engine.clone(),
                owner: owner(&c.work.owner)?,
                key: StepKey(c.work.key.clone()),
                last: c.last,
                records: c.records.clone(),
            })
        };
        let mut contents = Contents {
            streaks,
            sources,
            fence: self.fence,
            last: self.completed.last().map_or(0, |done| done.last),
            attempts: self.pending.iter().map(attempt).collect::<Result<_, _>>()?,
            completions: self
                .completed
                .iter()
                .map(completion)
                .collect::<Result<_, _>>()?,
            records: self
                .records
                .iter()
                .map(|r| Ok(r.record(&owner(&r.work.owner)?)))
                .collect::<Result<_, Unsure>>()?,
            engines: self
                .engines
                .into_iter()
                .map(|(name, e)| (name, engine(e)))
                .collect(),
        };
        contents.sort();
        match contents.flaw() {
            Some(flaw) => Err(Unsure(flaw.into())),
            None => Ok(contents),
        }
    }
}

impl FileSeat {
    /// Everything in this seat, for another one that takes over. Keep every other
    /// user of the file away until that one has it, or their later work is lost.
    ///
    /// # Errors
    /// Fails if the file cannot be read or contradicts itself.
    pub fn contents(&self) -> Result<Contents, Unsure> {
        self.file.read_blocking()?.contents()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_an_earlier_version_can_be_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engines.json");
        std::fs::write(&path, include_bytes!("../../../tests/legacy-seat.json")).unwrap();
        let contents = FileSeat::open(path).unwrap().contents().unwrap();
        assert!(!contents.records.is_empty());
    }
}
