// SPDX-License-Identifier: AGPL-3.0-only
//! A journal edit does not advance either seat cursor. Keep exact, word-free
//! identities so a later revision of a corrected line is still admissible.
use super::*;
use crate::mind::engine::{kind, ledger::parts};

#[derive(Default)]
pub(super) struct Originals {
    pub lines: HashMap<String, (u64, Arc<SourceRef>)>,
    talks: HashMap<String, u64>,
}

fn talk_key(id: &str) -> String {
    id.replace('%', "%25").replace('/', "%2F")
}

impl Originals {
    pub fn new(stretches: &HashMap<SourceRef, journal::Position>) -> Result<Self, WorkerError> {
        let mut index = Self::default();
        for (talk, position) in stretches {
            let key = talk_key(&talk.id);
            index.talks.insert(key, talk.revision);
            let talk = Arc::new(talk.clone());
            for line in position.lines.iter() {
                if let Some((revision, _)) = index
                    .lines
                    .insert(line.id.clone(), (line.revision, talk.clone()))
                    && revision != line.revision
                {
                    return Err(WorkerError("conflicting journal revisions".into()));
                }
            }
        }
        Ok(index)
    }

    fn replaced(&self, key: &psyche_outlets::commit::StepKey) -> bool {
        let Some(("form", path)) = parts(key) else {
            return false;
        };
        let mut fields = path.split('/');
        let Some(current) = fields.next().and_then(|id| self.talks.get(id)) else {
            return false;
        };
        fields
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n < *current)
    }
}

#[derive(Clone, Default)]
pub(super) struct Revisions {
    pub originals: Arc<Originals>,
    pub retired: Arc<HashSet<SourceRef>>,
}

impl Revisions {
    // Seat records are topologically ordered. Coverage survives the loss of
    // earlier records and identifies removed lines even on a clean replay.
    pub fn visit(&mut self, row: &Record) -> Result<bool, WorkerError> {
        let replaced = self.originals.replaced(&row.key);
        if replaced && row.proposal.kind == kind::LEFT_OUT {
            #[derive(serde::Deserialize)]
            struct Coverage {
                ids: Vec<Ref>,
            }
            let coverage: Coverage = serde_json::from_str(&row.proposal.body.0)
                .map_err(|_| WorkerError("invalid form coverage".into()))?;
            for line in coverage.ids {
                if !self.originals.lines.contains_key(&line.id) {
                    Arc::make_mut(&mut self.retired).insert((&line).into());
                }
            }
        }
        for source in &row.proposal.made_from {
            if source.id.starts_with("record:") {
                continue;
            }
            let changed = match self.originals.lines.get(&source.id) {
                Some((revision, _)) => source.revision < *revision,
                // Peer evidence always names a journal line. A clean rebuild
                // may have no older projection left to report its removal.
                None => {
                    replaced || matches!(row.proposal.kind.as_str(), kind::DEDUCTION | kind::PEER)
                }
            };
            if changed {
                Arc::make_mut(&mut self.retired).insert(source.clone());
            }
        }
        if row
            .proposal
            .made_from
            .iter()
            .any(|s| self.retired.contains(s))
        {
            Arc::make_mut(&mut self.retired).insert(record(row.seq));
            return Ok(false);
        }
        Ok(true)
    }
}

impl Engine {
    pub(in crate::mind::engine) fn retired(
        &self,
        owner: &Owner,
    ) -> Result<Arc<HashSet<SourceRef>>, WorkerError> {
        Ok(self
            .pending
            .lock()
            .map_err(|_| WorkerError("request cache".into()))?
            .entry(owner.clone())
            .or_default()
            .retired
            .clone())
    }

    pub(super) fn progress(&self, owner: &Owner) -> Result<Arc<Progress>, WorkerError> {
        Ok(self
            .sync
            .0
            .lock()
            .map_err(|_| WorkerError("follow state".into()))?
            .entry(owner.clone())
            .or_default()
            .clone())
    }

    pub(super) async fn revisions(
        &self,
        owner: &Owner,
        saved: &Progress,
        stretches: &HashMap<SourceRef, journal::Position>,
    ) -> Result<Revisions, WorkerError> {
        if saved.revisions.originals.talks.len() == stretches.len()
            && stretches.keys().all(|s| saved.stretches.contains_key(s))
            && !stretches.is_empty()
        {
            return Ok(saved.revisions.clone());
        }
        let originals = Arc::new(Originals::new(stretches)?);
        let mut retired = saved.revisions.retired.clone();
        let previous = if saved.stretches.is_empty() {
            // A stretch can be edited before extraction leaves any receipts.
            // For pre-upgrade lines, Past supplies the complete membership of
            // each journal session. Leave independent host sessions alone.
            let sessions: HashSet<_> = stretches.values().map(|p| p.session.as_str()).collect();
            let mut previous = Vec::new();
            for (line, session, talk) in self.view.indexed_lines(owner).await.map_err(unsure)? {
                if let Some(s) = talk {
                    if let Some(current) = originals.talks.get(&talk_key(&s.id))
                        && *current < s.revision
                    {
                        return Err(WorkerError("journal behind view".into()));
                    }
                    previous.push(line);
                } else if originals.lines.contains_key(&line.id)
                    || sessions.contains(session.as_str())
                {
                    previous.push(line);
                }
            }
            previous
        } else {
            saved
                .stretches
                .iter()
                .filter(|(s, _)| !stretches.contains_key(*s))
                .flat_map(|(_, p)| p.lines.iter().cloned())
                .collect()
        };
        for line in previous {
            match originals.lines.get(&line.id) {
                Some((revision, _)) if *revision == line.revision => continue,
                Some((revision, _)) if *revision < line.revision => {
                    return Err(WorkerError("journal behind view".into()));
                }
                _ => {
                    Arc::make_mut(&mut retired).insert((&line).into());
                }
            }
        }
        Ok(Revisions { originals, retired })
    }

    pub(in crate::mind::engine) async fn originals(
        &self,
        owner: &Owner,
        refs: &[Ref],
    ) -> Result<HashMap<Ref, Said>, WorkerError> {
        let progress = self.progress(owner)?;
        let mut wanted = HashMap::<_, HashSet<_>>::new();
        for line in refs {
            let Some((revision, talk)) = progress.revisions.originals.lines.get(&line.id) else {
                return Err(WorkerError("unknown reflection source".into()));
            };
            if *revision != line.revision {
                return Err(WorkerError("stale reflection source".into()));
            }
            wanted.entry(talk).or_default().insert(line);
        }
        let mut result = HashMap::new();
        for (source, lines) in wanted {
            let stretch = self
                .past
                .stretch(owner, source)
                .await
                .map_err(unsure)?
                .filter(|s| s.source == **source)
                .ok_or_else(|| WorkerError("reflection journal changed".into()))?;
            for line in journal::convert(
                owner,
                self.person_label(owner),
                self.past_epoch,
                stretch,
                &mut 0,
            )? {
                if lines.contains(&line.source) {
                    result.insert(line.source.clone(), line);
                }
            }
        }
        Ok(result)
    }
}
