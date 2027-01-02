// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_loop::{Event as Input, Limits, Mark, Run, State};
use psys_types::ActResult;
use std::collections::{HashMap, HashSet};

// Opening words and tail settlement precede the first reducer decision.
fn clean_restart(clean: &mut bool, entry: &Entry) -> bool {
    if let Entry::Loop(input) = entry {
        return std::mem::take(clean) && matches!(input, Input::PowerOn);
    }
    false
}

#[test]
fn settlement_between_park_and_power_on_does_not_charge_a_death() {
    let mut clean = true;
    let restart = Entry::Loop(Input::PowerOn);
    assert!(!clean_restart(
        &mut clean,
        &Entry::Pending { id: "read".into() }
    ));
    assert!(!clean_restart(
        &mut clean,
        &ActResult::Unknown.into_entry("send".into())
    ));
    assert!(clean_restart(&mut clean, &restart));
    assert!(!clean_restart(&mut clean, &restart));
}

pub(super) async fn restore(
    bounds: Limits,
    session: &mut Session<Journal>,
    items: &[Item],
) -> Result<(Run, bool), Error> {
    let run_id = session.run();
    let mut withdrawn = HashSet::new();
    let mut parked = HashSet::new();
    let mut clean = false;
    let mut typed = items.iter().peekable();
    for (index, line) in session.read().iter().enumerate() {
        if let Some(item) = typed.next_if(|item| item.seq == index as u64 + 1) {
            if item.run == run_id && clean_restart(&mut clean, &item.event) {
                parked.insert(item.seq);
            }
            continue;
        }
        if !line.0.contains("take-back ") && !line.0.contains("parked") {
            continue;
        }
        let raw: serde_json::Value = serde_json::from_str(&line.0)
            .map_err(|_| Error::Invalid("invalid journal metadata"))?;
        if raw["run"] != run_id.0 {
            continue;
        }
        if raw["note"] == "parked" {
            clean = true;
        } else if let Some(id) = raw["note"]
            .as_str()
            .and_then(|s| s.strip_prefix("take-back "))
            .and_then(|s| s.parse::<u64>().ok())
        {
            withdrawn.insert(id);
        }
    }
    let (mut run, calls) = replay::restore(bounds, run_id, items, &withdrawn, &parked);
    if session.doubtful_tail().is_some() {
        // A lost launch receipt cannot prove the worker was never released.
        // The journal defers earlier reads, questions and children as needed.
        // Stop can change Waiting to Blocked before QuestionClosed is durable.
        let mut questions = HashMap::new();
        for item in items.iter().filter(|item| item.run == run_id) {
            match &item.event {
                Entry::Question { id, call, .. } => {
                    questions.insert(*id, call.act.id);
                }
                Entry::QuestionClosed { id, .. } => {
                    questions.remove(id);
                }
                _ => {}
            }
        }
        let mut pending: Vec<_> = calls.into_iter().collect();
        pending.sort_unstable_by_key(|&(_, index)| index);
        let mut outcomes = Vec::new();
        for (id, index) in pending {
            let (act, mark) = run
                .acts
                .get_mut(index)
                .ok_or(Error::Invalid("missing call decision during tail recovery"))?;
            if act.kind == Kind::Outward && !questions.values().any(|id| *id == act.id) {
                outcomes.push(ActResult::Unknown.into_entry(id.to_owned()));
                *mark = Mark::Unknown;
            }
        }
        session.settle_doubtful_tail(outcomes).await?;
    }
    Ok((run, clean))
}

impl Driver {
    pub(in crate::live) async fn stop_recovered(&mut self) -> Result<(), Error> {
        // Stop is durable. An in-memory Cut would see an empty worker queue
        // and falsely confirm exit. Check the journal's identities instead,
        // including when the previous writer died after recording Stop.
        self.queue.clear();
        let items = self.session.items()?.to_vec();
        let left = workers::settle(&mut self.session, &items, self.workers.as_mut(), true).await?;
        if self.run.state == State::Stopping {
            self.input(Input::Gone {
                cut: self.run.cuts,
                sure: left.is_empty(),
            })
            .await?;
        }
        Ok(())
    }

    pub(super) async fn resume(
        &mut self,
        items: &[Item],
        mut first: Option<(String, Delivery)>,
        clean: bool,
    ) -> Result<(), Error> {
        let continuing = self.active && !matches!(self.run.state, State::Stopping | State::Ended);
        if continuing && let Some((text, _)) = first.take() {
            // An unsuccessful reconciliation leaves its arrival at the tail.
            // An intervening placement, withdrawal or park makes it distinct.
            let retry = items.last().is_some_and(|i| {
                i.seq == self.opened
                    && i.run == self.session.run()
                    && matches!(&i.event, Entry::Words(m)
                        if m.delivery == Delivery::Boundary && m.text == text)
            });
            if !retry {
                self.say(text, vec![], Delivery::Boundary, None).await?;
            }
        }
        let interrupted = self.run.interrupting();
        let left =
            workers::settle(&mut self.session, items, self.workers.as_mut(), interrupted).await?;
        if interrupted && left.iter().any(|receipt| receipt.run == self.session.run()) {
            self.input(Input::Gone {
                cut: self.run.cuts,
                sure: false,
            })
            .await?;
            return self.effects().await;
        }
        for receipt in &left {
            if receipt.run == self.session.run()
                && let Some((act, mark)) = self.run.acts.get_mut(receipt.act as usize)
                && act.rev == receipt.revision
                && matches!(mark, Mark::Started(_))
            {
                *mark = if act.kind == Kind::Read {
                    Mark::Cut
                } else {
                    Mark::Unknown
                };
            }
        }
        if !left.is_empty() && continuing {
            self.settled().await?;
        }
        if continuing {
            if self.run.state != State::Ended {
                self.queue.clear();
                self.power_on(clean).await?;
            }
            return Ok(());
        }
        if self.run.state == State::Stopping {
            // A surviving command prevents confirmation of the pending cut.
            self.input(Input::Gone {
                cut: self.run.cuts,
                sure: left.is_empty(),
            })
            .await?;
        }
        // Answered can be durable without Ended if a worker failed during
        // the append. Let the driver finish it after the repair probe.
        if self.active && self.run.state == State::Ended && !self.needs_repair() {
            self.effects().await?;
        }
        if let Some((text, delivery)) = first {
            self.say(text, vec![], delivery, None).await?;
        }
        Ok(())
    }

    async fn power_on(&mut self, clean: bool) -> Result<(), Error> {
        if !clean {
            return self.input(Input::PowerOn).await;
        }
        let deaths = (self.run.deaths, self.run.all_deaths);
        let bounds = self.run.limits;
        self.run.deaths = 0;
        self.run.all_deaths = 0;
        self.run.limits.deaths = u64::MAX;
        self.run.limits.all_deaths = u64::MAX;
        self.input(Input::PowerOn).await?;
        (self.run.deaths, self.run.all_deaths) = deaths;
        self.run.limits = bounds;
        Ok(())
    }
}
