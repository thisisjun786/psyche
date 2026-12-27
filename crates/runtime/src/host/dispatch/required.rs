// SPDX-License-Identifier: MIT
//! Retry just the failed lookup. Successful siblings may have advanced
//! their own delivery indexes and must not be asked for the same notes twice.
use super::*;
use crate::{Module, host::session::Error};
use psyche_outlets::BoxFuture;
use psyche_record::{Session, Store};
use psyche_types::Entry;
use std::time::Duration;

const WAITS_MS: [u64; 2] = [50, 100];

trait RetryLog: Send {
    fn record_failure(&mut self, failure: Entry) -> BoxFuture<'_, Result<(), Error>>;
}

impl<S: Store> RetryLog for Session<S> {
    fn record_failure(&mut self, failure: Entry) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.record(failure).await?;
            Ok(())
        })
    }
}

impl Dispatcher {
    pub(in crate::host) async fn opening_notes(
        &self,
        input: OpeningIn,
        cancel: &Cancel,
    ) -> Result<Report<Notes>, Error> {
        // There is no session to resume until creation commits.
        let report = self
            .session_notes(&self.opening, input, cancel, &[], None)
            .await?;
        let mut notes = Vec::new();
        for (name, group) in report.value {
            notes.extend(group.into_iter().map(|note| (name.clone(), note)));
        }
        Ok(Report {
            value: notes,
            failures: report.failures,
        })
    }

    pub(in crate::host) async fn heard_groups<S: Store>(
        &self,
        input: HeardIn,
        cancel: &Cancel,
        session: &mut Session<S>,
    ) -> Result<Report<Vec<(String, Vec<Note>)>>, Error> {
        // A placement and all its contributions share a batch. PowerOn and
        // new boundary words cannot reset an outstanding search's budget.
        // A masked slot name cannot identify a durable retry budget.
        for slot in &self.heard {
            if let Some(module) = Module::contribution(&slot.name)
                && (session.stored_text(&slot.name) != slot.name
                    || session.stored_text(Heard::NAME) != Heard::NAME)
            {
                return Err(Error::Unavailable(module));
            }
        }
        let prior: Vec<_> = session
            .items()?
            .iter()
            .rev()
            .take_while(|i| i.run == session.run() && !matches!(i.event, Entry::Placed(_)))
            .filter_map(|i| match &i.event {
                Entry::PlugFailed { plug, outlet, .. } if outlet == Heard::NAME => {
                    Some(plug.clone())
                }
                _ => None,
            })
            .collect();
        self.session_notes(&self.heard, input, cancel, &prior, Some(session))
            .await
    }

    async fn session_notes<O: Outlet<Out = Vec<Note>>>(
        &self,
        slots: &[Slot<O>],
        input: O::In,
        cancel: &Cancel,
        prior: &[String],
        mut log: Option<&mut dyn RetryLog>,
    ) -> Result<Report<Vec<(String, Vec<Note>)>>, Error> {
        let input = Arc::new(input);
        let mut report = call::dispatch(slots, input.clone(), cancel, &self.clock).await;
        if report.failures.is_empty() {
            return Ok(report);
        }
        let mut optional = vec![];
        for mut failure in report.failures {
            let Some(module) = Module::contribution(&failure.plug) else {
                optional.push(failure);
                continue;
            };
            let slot = slots
                .iter()
                .find(|s| s.name == failure.plug)
                .expect("dispatched slot");
            let used = prior.iter().filter(|name| **name == failure.plug).count();
            let mut waits = WAITS_MS.iter().skip(used);
            loop {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if let Some(writer) = log.as_deref_mut() {
                    writer
                        .record_failure(Entry::PlugFailed {
                            plug: failure.plug.clone(),
                            outlet: failure.outlet.clone(),
                            why: format!("{:?}", failure.reason),
                        })
                        .await?;
                }
                let Some(&ms) = waits.next().filter(|_| {
                    matches!(
                        failure.reason,
                        Reason::Failed | Reason::Late | Reason::Unavailable
                    )
                }) else {
                    return Err(Error::Unavailable(module));
                };
                tokio::select! {
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
                let mut retry = call::dispatch(
                    std::slice::from_ref(slot),
                    input.clone(),
                    cancel,
                    &self.clock,
                )
                .await;
                if let Some(next) = retry.failures.pop() {
                    failure = next;
                } else {
                    report.value.extend(retry.value);
                    break;
                }
            }
        }
        report.failures = optional;
        report
            .value
            .sort_by_key(|(name, _)| slots.iter().position(|s| s.name == *name));
        Ok(report)
    }
}
