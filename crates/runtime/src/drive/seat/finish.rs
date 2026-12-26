// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

impl DriverSeat for FileSeat {
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move {
            let state = self.file.read()?;
            let step = claim.step();
            Ok(state.engines.get(&step.engine).is_some_and(|engine| {
                engine.running
                    && engine.generation == claim.generation()
                    && engine.halted(&step.owner).is_none()
            }) && state.pending.iter().any(|attempt| attempt.holds(claim)))
        })
    }

    fn halted<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .file
                .read()?
                .engines
                .get(engine)
                .and_then(|e| e.halted(owner)))
        })
    }

    fn resume<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            self.file.update(|state| {
                if let Some(e) = state.engines.get_mut(engine) {
                    e.clear(owner);
                }
                Ok(())
            })
        })
    }

    fn finish_step(
        &self,
        claim: Claim,
        proposal: Proposal,
        disposition: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        Box::pin(async move {
            let step = claim.step();
            let allowed = (self.allows)(&step.engine, &step.owner, &proposal.kind);
            self.file.update(|state| {
                if let Some(seq) = state.finished(step) {
                    return Ok(Committed::Already(seq));
                }
                let index = match state.authorize(&claim, &proposal) {
                    Ok(i) => i,
                    Err(reason) => return Ok(Committed::Refused(reason)),
                };
                if proposal.kind.trim().is_empty() {
                    return Ok(Committed::Refused(Refusal::Invalid));
                }
                if !allowed {
                    return Ok(Committed::Refused(Refusal::NotAllowed));
                }
                let engine = state
                    .engines
                    .get_mut(&step.engine)
                    .ok_or_else(|| Unsure("missing engine".into()))?;
                if engine.halted(&step.owner).is_some() {
                    return Ok(Committed::Refused(Refusal::Stopped));
                }
                let seq = increment(state.records.len() as u64)?;
                let row = Row {
                    seq,
                    work: state.pending.swap_remove(index).work,
                    kind: proposal.kind,
                    at: proposal.at.0,
                    body: proposal.body.0,
                    made_from: sources(&proposal.made_from),
                };
                for (id, revision) in &row.made_from {
                    state.sources.insert(id.clone(), Some(*revision));
                }
                state.sources.insert(row.source(), Some(1));
                state.records.push(row);
                match disposition {
                    Disposition::Ready => {}
                    Disposition::Answer => engine.clear(&step.owner),
                    Disposition::GiveUp => {
                        let owner = owner_parts(&step.owner);
                        if let Some(streak) =
                            engine.consecutive.iter_mut().find(|s| s.owner == owner)
                        {
                            streak.keys.push(step.key.0.clone());
                        } else {
                            engine.consecutive.push(Streak {
                                owner: owner.map(String::from),
                                keys: vec![step.key.0.clone()],
                            });
                        }
                        if engine.halted(&step.owner).is_some() {
                            state
                                .pending
                                .retain(|a| !a.work.belongs_to(&step.engine, &step.owner));
                        }
                    }
                }
                Ok(Committed::Written(seq))
            })
        })
    }
}
