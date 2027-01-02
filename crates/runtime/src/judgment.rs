// SPDX-License-Identifier: AGPL-3.0-only
//! Bounded, read-only estimates for engines. The host binds one dedicated
//! model path and owns source visibility, accounting and the stop signal.
pub use crate::drive::receipts::JudgmentReceipt;
use crate::host::dispatch::{Clock, SystemClock};
use psys_outlets::{
    At, BoxFuture, Cancel,
    budget::{Allowance, Charge, Completion, Settle, Task},
    judgment::*,
};
use std::{
    collections::HashMap,
    sync::{Arc, Once},
};

/// Implement on a run-local host. Checks must be local and nonblocking.
pub trait JudgmentHost: Send + Sync {
    /// Authorize the full snapshot, including owner, visibility and revision.
    /// Return false on withdrawal or uncertainty.
    fn is_current(&self, scope: &JudgmentScope) -> bool;
    /// Recheck withdrawals outside this process. The runner waits for this
    /// before each send and again before releasing any answer.
    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
    /// Append to private usage accounting, never to the conversation.
    fn record(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
    /// Notify the operator and stop the run and its external workers.
    fn alert_and_stop(&self, scope: &JudgmentScope);
}

pub struct JudgmentRunner {
    provider: Option<Arc<dyn JudgmentProvider>>,
    host: Arc<dyn JudgmentHost>,
    outage: Cancel,
    alert: Once,
    budget: Option<Arc<dyn Allowance>>,
}

impl JudgmentRunner {
    pub fn new(provider: Option<Arc<dyn JudgmentProvider>>, host: Arc<dyn JudgmentHost>) -> Self {
        Self {
            provider,
            host,
            outage: Cancel::default(),
            alert: Once::new(),
            budget: None,
        }
    }

    /// Share the session's judgment slot across runners. Each provider chunk is
    /// admitted and counted by itself.
    pub fn with_budget(mut self, budget: Arc<dyn Allowance>) -> Self {
        self.budget = Some(budget);
        self
    }

    async fn verify(
        &self,
        clock: &SystemClock,
        scope: &JudgmentScope,
        caller: Option<&SourceCheck<'_>>,
        cancel: &Cancel,
    ) -> Result<(), JudgmentError> {
        self.check(scope, cancel)?;
        let standing = async {
            self.host.is_standing(scope).await
                && match caller {
                    Some(standing) => standing().await,
                    None => true,
                }
        };
        let standing = tokio::select! {
            standing = standing => standing,
            _ = cancel.cancelled() => return Err(JudgmentError::Cancelled),
            // The caller rechecks the clock and reports the timeout.
            _ = clock.until(scope.deadline) => true,
        };
        if !standing {
            return Err(JudgmentError::StaleRevision);
        }
        self.check(scope, cancel)
    }

    fn check(&self, scope: &JudgmentScope, cancel: &Cancel) -> Result<(), JudgmentError> {
        if self.outage.is_cancelled() {
            cancel.cancel();
            return Err(JudgmentError::GatewayOutage);
        }
        if cancel.is_cancelled() {
            return Err(JudgmentError::Cancelled);
        }
        if !self.host.is_current(scope) {
            return Err(JudgmentError::StaleRevision);
        }
        Ok(())
    }

    /// Partition independent questions in first-seen order. Each group is
    /// still subject to the bound route, host authorization and provider cap.
    pub async fn judge_independent(
        &self,
        questions: Vec<JudgmentQuestion>,
        cancel: &Cancel,
    ) -> Result<Vec<JudgmentOutcome>, JudgmentError> {
        if questions.is_empty() {
            return Err(JudgmentError::InvalidRequest);
        }
        let clock = &SystemClock::default();
        let deadlines: Vec<_> = questions.iter().map(|q| q.scope.deadline).collect();
        let mut results = vec![Err(FallbackReason::Unconfigured); questions.len()];
        let mut groups: Vec<(JudgmentBatchRequest, Vec<usize>)> = Vec::new();
        let mut scopes = HashMap::new();
        for (index, question) in questions.into_iter().enumerate() {
            let next = groups.len();
            let group = *scopes.entry(question.scope.clone()).or_insert_with(|| {
                groups.push((JudgmentBatchRequest { questions: vec![] }, vec![]));
                next
            });
            groups[group].0.questions.push(question);
            groups[group].1.push(index);
        }
        // Reject dependent work before the first paid call.
        for (request, _) in &groups {
            request.validate()?;
        }
        for (request, positions) in groups {
            for (index, outcome) in positions
                .into_iter()
                .zip(self.run(clock, request, None, cancel).await?)
            {
                results[index] = outcome;
            }
        }
        // A later group may have consumed an earlier one's remaining time.
        for scope in scopes.keys() {
            self.verify(clock, scope, None, cancel).await?;
        }
        let now = clock.now();
        for (outcome, deadline) in results.iter_mut().zip(deadlines) {
            if now >= deadline {
                *outcome = Err(FallbackReason::TimedOut);
            }
        }
        Ok(results)
    }

    async fn run(
        &self,
        clock: &SystemClock,
        request: JudgmentBatchRequest,
        standing: Option<&SourceCheck<'_>>,
        cancel: &Cancel,
    ) -> Result<Vec<JudgmentOutcome>, JudgmentError> {
        request.validate()?;
        let scope = request.questions[0].scope.clone();
        self.check(&scope, cancel)?;
        let count = request.questions.len();
        let timed_out = || vec![Err(FallbackReason::TimedOut); count];
        if clock.now() >= scope.deadline {
            return Ok(timed_out());
        }
        let Some(provider) = self
            .provider
            .as_deref()
            .filter(|p| p.model_path() == scope.model_path)
        else {
            return Ok(vec![Err(FallbackReason::Unconfigured); count]);
        };
        let mut outcomes = vec![Err(FallbackReason::UnsupportedPrimitive); count];
        let mut positions = Vec::new();
        let mut questions = Vec::new();
        for (index, q) in request.questions.into_iter().enumerate() {
            if !matches!(q.primitive, Primitive::Box { .. }) || provider.supports_box() {
                positions.push(index);
                questions.push(q);
            }
        }
        let cap = provider.batch_cap().get();
        for (offset, (chunk, indices)) in
            questions.chunks(cap).zip(positions.chunks(cap)).enumerate()
        {
            self.verify(clock, &scope, standing, cancel).await?;
            let now = clock.now();
            if now >= scope.deadline {
                return Ok(timed_out());
            }
            let permit = match self
                .budget
                .as_ref()
                .map(|b| b.clone().admit(Task::Judgment))
                .transpose()
            {
                Ok(permit) => permit,
                Err(reason) => {
                    for &index in &positions[offset * cap..] {
                        outcomes[index] = Err(FallbackReason::BudgetDeferred(reason));
                    }
                    break;
                }
            };
            let mut attempt = Attempt::new(self.host.as_ref(), clock, &scope, chunk, permit);
            let result = self
                .send(provider, chunk, standing, cancel, &mut attempt, now)
                .await;
            attempt.receipt.outcomes = match &result {
                Ok(answers) => Ok(answers
                    .iter()
                    .map(|a| a.as_ref().map(|_| ()).map_err(|&e| e))
                    .collect()),
                Err(error) => Err(*error),
            };
            let answers = result?;
            // One brief fault must not use up the whole outage allowance.
            let failed = answers.iter().find_map(|answer| match answer {
                Err(
                    reason @ (FallbackReason::Transient
                    | FallbackReason::TimedOut
                    | FallbackReason::BudgetDeferred(_)),
                ) => Some(*reason),
                _ => None,
            });
            for (&index, answer) in indices.iter().zip(answers) {
                outcomes[index] = answer;
            }
            if let Some(reason) = failed {
                for &index in positions.iter().skip((offset + 1) * cap) {
                    outcomes[index] = Err(reason);
                }
                break;
            }
        }
        self.verify(clock, &scope, standing, cancel).await?;
        if clock.now() >= scope.deadline {
            return Ok(timed_out());
        }
        Ok(outcomes)
    }

    async fn send(
        &self,
        provider: &dyn JudgmentProvider,
        chunk: &[JudgmentQuestion],
        standing: Option<&SourceCheck<'_>>,
        cancel: &Cancel,
        attempt: &mut Attempt<'_>,
        now: At,
    ) -> Result<Vec<JudgmentOutcome>, JudgmentError> {
        let (clock, scope) = (attempt.clock, attempt.scope);
        let limit = At(now.0.saturating_add(provider.time_limit_ms())).min(scope.deadline);
        // Durable admission may have consumed the remaining time. Do not
        // construct a provider future after cancellation or expiry.
        self.check(scope, cancel)?;
        if clock.now() >= limit {
            return Ok(vec![Err(FallbackReason::TimedOut); chunk.len()]);
        }
        attempt.sent = true;
        let current = || -> BoxFuture<'_, bool> {
            Box::pin(async move { self.verify(clock, scope, standing, cancel).await.is_ok() })
        };
        let response = tokio::select! {
            biased;
            // Collect already available billing and gateway health first.
            // Cancellation and time are checked again before releasing advice.
            response = provider.send_while(chunk, &current, cancel) => response,
            _ = self.outage.cancelled() => {
                cancel.cancel();
                return Err(JudgmentError::GatewayOutage);
            },
            _ = cancel.cancelled() => return Err(JudgmentError::Cancelled),
            _ = clock.until(limit) => return Ok(vec![Err(FallbackReason::TimedOut);chunk.len()]),
        };
        attempt.receipt.usage = response.usage;
        let provenance = response.provenance;
        attempt.receipt.provenance = response.answers.is_ok().then_some(provenance);
        let answers = match response.answers {
            Err(ProviderError::GatewayOutage) => {
                self.outage.cancel();
                cancel.cancel();
                self.alert.call_once(|| self.host.alert_and_stop(scope));
                return Err(JudgmentError::GatewayOutage);
            }
            Err(ProviderError::BudgetDeferred(stop)) => {
                vec![Err(FallbackReason::BudgetDeferred(stop)); chunk.len()]
            }
            Err(ProviderError::Unsupported) => {
                vec![Err(FallbackReason::UnsupportedPrimitive); chunk.len()]
            }
            Err(ProviderError::Transient) => vec![Err(FallbackReason::Transient); chunk.len()],
            Ok(answers) => reconcile(chunk, answers, provenance),
        };
        self.check(scope, cancel)?;
        if clock.now() >= limit {
            return Ok(vec![Err(FallbackReason::TimedOut); chunk.len()]);
        }
        Ok(answers)
    }
}

impl JudgmentOutlet for JudgmentRunner {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.provider.as_ref().map(|provider| provider.batch_cap())
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let clock = &SystemClock::default();
            self.run(clock, request, None, cancel).await
        })
    }

    fn judge_while<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let clock = &SystemClock::default();
            self.run(clock, request, Some(standing), cancel).await
        })
    }
}

fn reconcile(
    chunk: &[JudgmentQuestion],
    answers: Vec<(u64, Judgment)>,
    provenance: Provenance,
) -> Vec<JudgmentOutcome> {
    let invalid = || vec![Err(FallbackReason::InvalidResponse); chunk.len()];
    if answers.len() != chunk.len() {
        return invalid();
    }
    let mut by_id: HashMap<_, _> = answers.into_iter().collect();
    if by_id.len() != chunk.len() || !chunk.iter().all(|q| by_id.contains_key(&q.id)) {
        return invalid();
    }
    chunk
        .iter()
        .map(|q| {
            let answer = by_id.remove(&q.id).ok_or(FallbackReason::InvalidResponse)?;
            if answer == Judgment::Refused {
                return Err(FallbackReason::Refused);
            }
            let confidence = answer
                .confidence(&q.primitive)
                .ok_or(FallbackReason::InvalidResponse)?;
            if confidence < provenance.required(q.min_confidence) {
                return Err(FallbackReason::LowConfidence);
            }
            Ok(answer)
        })
        .collect()
}

// A caller can drop the future at its own deadline. Preserve a measurement
// even when the provider has not reported any counts.
struct Attempt<'a> {
    host: &'a dyn JudgmentHost,
    clock: &'a SystemClock,
    scope: &'a JudgmentScope,
    receipt: JudgmentReceipt,
    sent: bool,
    permit: Option<Box<dyn Settle>>,
}

impl<'a> Attempt<'a> {
    fn new(
        host: &'a dyn JudgmentHost,
        clock: &'a SystemClock,
        scope: &'a JudgmentScope,
        questions: &[JudgmentQuestion],
        permit: Option<Box<dyn Settle>>,
    ) -> Self {
        Self {
            host,
            clock,
            scope,
            permit,
            sent: false,
            receipt: JudgmentReceipt {
                question_ids: questions.iter().map(|q| q.id).collect(),
                outcomes: Err(JudgmentError::Cancelled),
                usage: None,
                provenance: None,
            },
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if let Some(permit) = self.permit.take() {
            let completion = match &self.receipt.outcomes {
                Err(JudgmentError::Cancelled | JudgmentError::StaleRevision) => {
                    Completion::Interrupted
                }
                Err(_) => Completion::Failed,
                Ok(outcomes)
                    if outcomes.iter().any(|outcome| {
                        matches!(
                            outcome,
                            Err(FallbackReason::Transient
                                | FallbackReason::TimedOut
                                | FallbackReason::InvalidResponse)
                        )
                    }) =>
                {
                    Completion::Failed
                }
                Ok(_) => Completion::Completed,
            };
            if self.sent {
                permit.settle(Charge::judgment(self.receipt.usage.as_ref()), completion);
            } else {
                // Admission counts, but a call that never left costs nothing.
                let charge = Charge {
                    cost_micros: Some(0),
                    ..Charge::default()
                };
                permit.settle(charge, Completion::Interrupted);
            }
        }
        self.host.record(self.scope, &self.receipt);
    }
}
