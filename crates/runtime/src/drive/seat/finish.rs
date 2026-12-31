// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::canon;

impl DriverSeat for FileSeat {
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move {
            let state = self.file.read().await?;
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
                .read()
                .await?
                .engines
                .get(engine)
                .and_then(|e| e.halted(owner)))
        })
    }

    fn give_ups<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<u32, Unsure>> {
        Box::pin(async move {
            let state = self.file.read().await?;
            let engine = state.engines.get(engine);
            Ok(engine.map_or(0, |e| e.give_ups(owner)))
        })
    }

    fn resume<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            self.file
                .update(|state| {
                    if let Some(e) = state.engines.get_mut(engine) {
                        e.clear(owner);
                    }
                    Ok(())
                })
                .await
        })
    }

    fn finish_step(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
        disposition: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        Box::pin(async move {
            let step = claim.step();
            let allowed = proposals
                .iter()
                .all(|p| (self.allows)(&step.engine, &step.owner, &p.kind));
            let written = |result: &Committed| matches!(result, Committed::Written(_));
            self.file
                .update_if(written, |state| {
                    if let Some(done) = state.finished(step) {
                        return Ok(Committed::Already(done.records.clone()));
                    }
                    let index = match state.authorize(&claim, &proposals) {
                        Ok(i) => i,
                        Err(reason) => return Ok(Committed::Refused(reason)),
                    };
                    if proposals.iter().any(|p| p.kind.trim().is_empty()) {
                        return Ok(Committed::Refused(Refusal::Invalid));
                    }
                    if !allowed {
                        return Ok(Committed::Refused(Refusal::NotAllowed));
                    }
                    let engine_of = |seq| {
                        let row = state.records.iter().find(|row| row.seq == seq);
                        row.map(|row| row.work.engine.clone())
                    };
                    let opened = state.records.iter().filter(|row| {
                        row.kind == canon::OPENED && row.work.belongs_to(&step.engine, &step.owner)
                    });
                    let opened = opened.max_by_key(|row| (!row.body.is_empty(), row.seq));
                    let opened = opened.map(|row| row.body.as_str());
                    if let Err(reason) = canon::admit(step, &proposals, engine_of, opened) {
                        return Ok(Committed::Refused(reason));
                    }
                    let engine = state
                        .engines
                        .get_mut(&step.engine)
                        .ok_or_else(|| Unsure("missing engine".into()))?;
                    if engine.halted(&step.owner).is_some() {
                        return Ok(Committed::Refused(Refusal::Stopped));
                    }
                    let work = state.pending.swap_remove(index).work;
                    let mut last = state.completed.last().map_or(0, |done| done.last);
                    let mut records = Vec::with_capacity(proposals.len());
                    if proposals.is_empty() {
                        last = increment(last)?;
                    }
                    for proposal in proposals {
                        last = increment(last)?;
                        let row = Row {
                            seq: last,
                            work: work.clone(),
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
                        records.push(last);
                    }
                    state.completed.push(Completion {
                        last,
                        work,
                        records: records.clone(),
                    });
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
                    Ok(Committed::Written(records))
                })
                .await
        })
    }
}
