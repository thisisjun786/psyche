// SPDX-License-Identifier: AGPL-3.0-only
//! Retry just the failed lookup. Successful siblings may have advanced
//! their own delivery indexes and must not be asked for the same notes twice.
use super::*;
use crate::{Module, host::session::Error};
use psyche_outlets::BoxFuture;
use psyche_record::{Session, Store};
use psyche_types::Entry;
use std::time::Duration;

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
            .session_notes(&self.opening, input, cancel, &[], None, &|| {})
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
        reset: &(dyn Fn() + Sync),
    ) -> Result<Report<Vec<(String, Vec<Note>)>>, Error> {
        // A placement and all its contributions share a batch. PowerOn and
        // new boundary words cannot reset an outstanding search's budget.
        // A masked slot name cannot identify a durable retry budget.
        for slot in &self.heard {
            if let Some(required) = self.required(&slot.name)
                && (session.stored_text(&slot.name) != slot.name
                    || session.stored_text(Heard::NAME) != Heard::NAME)
            {
                return Err(Error::Unavailable(Module::Engine(required.engine.clone())));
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
        self.session_notes(&self.heard, input, cancel, &prior, Some(session), reset)
            .await
    }

    async fn session_notes<O: Outlet<Out = Vec<Note>>>(
        &self,
        slots: &[Slot<O>],
        input: O::In,
        cancel: &Cancel,
        prior: &[String],
        mut log: Option<&mut dyn RetryLog>,
        reset: &(dyn Fn() + Sync),
    ) -> Result<Report<Vec<(String, Vec<Note>)>>, Error> {
        let input = Arc::new(input);
        // A plug can mark a note as delivered when it returns. The declared
        // order reserves that lookup until the others succeed. An optional
        // plug can also consume a one-time update, so those come last.
        let mut ready = Vec::new();
        let mut required: Vec<_> = slots
            .iter()
            .filter_map(|slot| self.required(&slot.name).map(|r| (r, slot)))
            .collect();
        required.sort_by_key(|(declared, _)| declared.order);
        for (declared, slot) in required {
            let used = prior.iter().filter(|name| **name == slot.name).count();
            let mut waits = declared.retry_ms.iter().skip(used);
            loop {
                let mut attempt = call::dispatch(
                    std::slice::from_ref(slot),
                    input.clone(),
                    cancel,
                    &self.clock,
                )
                .await;
                let Some(failure) = attempt.failures.pop() else {
                    ready.extend(attempt.value);
                    break;
                };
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
                    return Err(Error::Unavailable(Module::Engine(declared.engine.clone())));
                };
                tokio::select! {
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
                // A failed attempt may have advanced a collector's scratch
                // view. Only notes already committed count as delivered.
                reset();
            }
        }
        let mut report = call::dispatch_if(slots, input, cancel, &self.clock, |name| {
            self.required(name).is_none()
        })
        .await;
        if ready.is_empty() {
            return Ok(report);
        }
        // Preserve registration order in the journal and on the wire.
        report.value.extend(ready);
        report
            .value
            .sort_by_key(|(name, _)| slots.iter().position(|s| s.name == *name));
        Ok(report)
    }
}
