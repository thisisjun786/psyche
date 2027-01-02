// SPDX-License-Identifier: AGPL-3.0-only
//! Prepare the next summary while the conversation goes on.
//!
//! The call starts once the conversation nears its limit and reads the same
//! prefix. Its text waits here until a cut is due, so the prefix stays cached
//! as long as it would have. The cut then covers only what the summary has
//! read. Whatever was said, done or settled since follows it unchanged.
//!
//! A withdrawal, another cut or a change of model ends it. The receipt is in
//! the journal either way, under [`Receipt::BESIDE`], and one that no
//! [`PREPARED`](crate::compact::PREPARED) cut follows was paid for nothing.
use super::*;
use crate::live::model::Call;
use psys_types::{Cancel, Request};
use tokio::task::JoinHandle;

/// Calls between two cuts. After that the conversation waits for its summary
/// like before, so a run of failures or withdrawals cannot cost much.
const MOST: usize = 2;

/// Start here and not at the limit: three quarters of what fits before a cut.
const fn near(limit: u64) -> u64 {
    limit / 4 * 3
}

pub(in crate::live) struct Early {
    reduction: Reduction,
    cancel: Guard,
    state: State,
}

/// However this ends, no call goes on for a summary that nobody will use.
struct Guard(Cancel);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

enum State {
    Running(JoinHandle<Report>),
    Ready(String),
    /// Cancelled. Only its receipt still matters.
    Ending(JoinHandle<Report>),
}

/// Whether something after `through` changed what a summary made there may say.
fn overtaken(items: &[Item], through: u64) -> bool {
    let mut since = items.iter().rev().take_while(|i| i.seq > through);
    since.any(|i| {
        matches!(
            i.event,
            Entry::Withdrawn { .. } | Entry::Shortened(_) | Entry::ModelChanged { .. }
        )
    })
}

impl Early {
    /// The end of the call. Pending forever once it has been taken.
    pub(in crate::live) async fn finished(&mut self) -> Option<Report> {
        match &mut self.state {
            State::Running(task) | State::Ending(task) => task.await.ok(),
            State::Ready(_) => std::future::pending().await,
        }
    }
}

/// What the next request does about a summary under way.
pub(in crate::live) enum Step {
    /// Nothing is due or prepared. Plan as usual.
    None,
    Apply,
    /// A cut is due and its summary is not. There is still room to answer.
    GoOn,
    Wait,
}

impl Driver {
    pub(in crate::live) fn rank(&self, reduction: &Reduction) -> Result<(), Error> {
        if let Some(advisor) = &self.app.parts.advisor {
            let context = self.advice_context()?;
            let scores =
                reduction.score_retention(|candidate| advisor.retention(context, candidate));
            advisor.ranked(context, &scores);
        }
        Ok(())
    }

    /// The cut to prepare beside this request, and its prompt.
    pub(in crate::live) fn plan_early(
        &self,
        request: &Request,
    ) -> Result<Option<(Reduction, Request)>, Error> {
        let parts = &self.app.parts;
        if !parts.early_summary || self.early.is_some() {
            return Ok(None);
        }
        let Some(window) = self.app.window(self.session.key(), &request.model) else {
            return Ok(None);
        };
        let items = self.session.items()?;
        let spent = items
            .iter()
            .rev()
            .take_while(|i| !matches!(i.event, Entry::Shortened(_)))
            .filter(|i| matches!(&i.event, Entry::Used(r) if r.beside()))
            .count();
        let budget = budget(window, request);
        let used = Costs::new(items).used(items, request);
        if spent >= MOST || used <= near(window.saturating_sub(budget.reserve)) {
            return Ok(None);
        }
        let due = Trigger::Automatic { used: u64::MAX };
        let Some(reduction) = reduce(self.run.compacted, items, budget, due)? else {
            return Ok(None);
        };
        // A cut that is due takes the time to read it in parts.
        if self.too_small(request, used) {
            return Ok(None);
        }
        // Only shorter results would be gained. That needs no summary yet.
        if reduction.candidates().is_empty() {
            return Ok(None);
        }
        let prompt = reduction
            .request(request)
            .ok_or(Error::Invalid("missing summary prompt"))?;
        self.rank(&reduction)?;
        Ok(Some((reduction, prompt)))
    }

    pub(in crate::live) fn launch_early(
        &mut self,
        format: Format,
        reduction: Reduction,
        request: Request,
    ) -> Result<(), Error> {
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        let items = self.session.items()?;
        let earlier = items
            .iter()
            .filter(|i| matches!(&i.event, Entry::Used(r) if r.beside()));
        let send = self.attempt(
            items,
            Call {
                summary: self.app.parts.summary_for(self.session.key()),
                format,
                used: Costs::new(items).used(items, &request),
                request,
                reset: None,
                number: Receipt::BESIDE,
                attempt: earlier.count() as u64 + 1,
            },
        );
        let cancel = Cancel::default();
        let host = self.app.private.clone();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let _person = host.person();
                send.send(cancel, |_| {}).await
            }
        });
        self.early = Some(Early {
            reduction,
            cancel: Guard(cancel),
            state: State::Running(task),
        });
        Ok(())
    }

    /// Give up what was prepared. A call under way still owes its receipt.
    pub(in crate::live) fn discard_early(&mut self) {
        let Some(mut early) = self.early.take() else {
            return;
        };
        early.cancel.0.cancel();
        let ready = State::Ready(String::new());
        if let State::Running(task) | State::Ending(task) =
            std::mem::replace(&mut early.state, ready)
        {
            early.state = State::Ending(task);
            self.early = Some(early);
        }
    }

    /// End it before the session or its run does, with its receipt recorded.
    pub(in crate::live) async fn end_early(&mut self) -> Result<(), Error> {
        self.discard_early();
        if let Some(mut early) = self.early.take()
            && let Some(mut report) = early.finished().await
        {
            self.receipt(&mut report).await?;
        }
        Ok(())
    }

    /// The call has ended. Nothing of it reaches the conversation yet.
    pub(in crate::live) async fn prepared(&mut self, report: Option<Report>) -> Result<(), Error> {
        let early = self.early.take();
        if let Some(mut report) = report {
            self.receipt(&mut report).await?;
            // Only a complete answer in words is a summary. A failure is not
            // tried again here: if a cut comes due without one, it waits for
            // its own and handles whatever is wrong with the model.
            if let Some(mut early) = early
                && matches!(early.state, State::Running(_))
                && report.error.is_none()
                && report.answer.end == Some(Stop::Done)
                && !report.text.trim().is_empty()
            {
                early.state = State::Ready(report.text);
                self.early = Some(early);
            }
        }
        if let Some(attempt) = self.waiting.take() {
            self.queue.push_back(Do::CallModel { attempt });
        }
        Ok(())
    }

    /// Decide on the session writer, right after withdrawals were recorded.
    pub(in crate::live) fn early_step(&mut self, request: &Request) -> Result<Step, Error> {
        let Some(early) = &self.early else {
            return Ok(Step::None);
        };
        let ready = match early.state {
            State::Ending(_) => return Ok(Step::None),
            State::Running(_) => false,
            State::Ready(_) => true,
        };
        let items = self.session.items()?;
        let Some(window) = self
            .app
            .window(self.session.key(), &request.model)
            .filter(|_| !overtaken(items, early.reduction.through))
        else {
            self.discard_early();
            return Ok(Step::None);
        };
        let costs = Costs::new(items);
        let used = costs.used(items, request);
        let limit = window.saturating_sub(budget(window, request).reserve);
        if used <= limit {
            return Ok(Step::None);
        }
        // Too much has come since. This cut would soon need another.
        if self.after(early.reduction.cut())? > near(limit) {
            self.discard_early();
            return Ok(Step::None);
        }
        Ok(if ready {
            Step::Apply
        } else if room_to_answer(window, used, request).is_some() {
            Step::GoOn
        } else {
            Step::Wait
        })
    }

    /// Estimated tokens of what follows a cut.
    fn after(&self, cut: u64) -> Result<u64, Error> {
        let items = self.session.items()?;
        let costs = Costs::apart(items);
        let tail = &items[items.partition_point(|i| i.seq <= cut)..];
        Ok(tail.iter().map(|i| costs.item(i)).sum())
    }

    /// Put the prepared summary in place of what it has read, then go on.
    pub(in crate::live) async fn apply_early(&mut self, attempt: u64) -> Result<(), Error> {
        let Some(Early {
            mut reduction,
            state: State::Ready(text),
            ..
        }) = self.early.take()
        else {
            return Err(Error::Invalid("no prepared summary"));
        };
        let items = self.session.items()?;
        let opened = crate::live::delegation::settings(items)?;
        let model = crate::live::opening::current(opened, items).model;
        // Like a cut planned now, shorten results only if the tail is long.
        let window = self
            .app
            .window(self.session.key(), &model)
            .unwrap_or(u64::MAX);
        let shrink = self.after(reduction.cut())? > window / 2;
        let summary = reduction
            .renew(items, shrink)
            .and_then(|()| reduction.finish(Some(text), vec![]))
            .map_err(|e| Error::Failure(format!("cannot apply summary: {e:?}")))?;
        if self.commit_cut(summary, vec![], false).await? {
            self.queue.push_back(Do::CallModel { attempt });
        }
        Ok(())
    }
}

#[cfg(test)]
mod properties;
