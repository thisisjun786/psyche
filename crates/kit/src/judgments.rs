// SPDX-License-Identifier: AGPL-3.0-only
//! Advice from a judge that must never stop a conversation. One product route
//! and budget serve a session. A new runner binds each snapshot.
use crate::Report;
use psyche_outlets::{
    BoxFuture, Cancel,
    budget::Allowance,
    commit::Commit,
    judgment::{
        FallbackReason, JudgmentBatchRequest, JudgmentError, JudgmentOutcome, JudgmentOutlet,
        JudgmentProvider, JudgmentScope, SourceCheck,
    },
};
use psyche_runtime::{
    RunHealth,
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};
use psyche_types::{At, Owner, SessionKey, SourceRef};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

pub const CONFIDENCE: f32 = 0.7;

/// Private host callback. Never append these to the conversation. Return
/// promptly without blocking the writer.
pub trait JudgmentObserver: Send + Sync {
    fn receipt(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
}

pub struct Route {
    key: SessionKey,
    provider: Arc<dyn JudgmentProvider>,
    budget: Arc<dyn Allowance>,
    hidden: Vec<String>,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    health: OnceLock<RunHealth>,
    /// Shown once for each outage.
    outage: &'static str,
    report: Report,
    /// Whether the person has been told about the current outage.
    alerted: Arc<AtomicBool>,
}

struct Snapshot {
    scope: JudgmentScope,
    health: RunHealth,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    sources: Vec<SourceRef>,
    alerted: Arc<AtomicBool>,
    outage: &'static str,
    report: Report,
}

/// Judgments only advise. A judge that is down may cost a check-in, but it
/// must not stop the conversation, so an outage ends here as missing answers.
/// The runner cancels the token it was given. It gets one of its own.
struct Detached(JudgmentRunner);

type Answers = Result<Vec<JudgmentOutcome>, JudgmentError>;

/// `own` is the token of the call. Cancelling it lets the runner book what the
/// call has already cost before it returns.
async fn detach(
    mut call: BoxFuture<'_, Answers>,
    count: usize,
    own: &Cancel,
    cancel: &Cancel,
) -> Answers {
    if cancel.is_cancelled() {
        return Err(JudgmentError::Cancelled);
    }
    let result = tokio::select! {
        biased;
        result = &mut call => result,
        _ = cancel.cancelled() => {
            own.cancel();
            call.await
        }
    };
    match result {
        Err(JudgmentError::GatewayOutage) => Ok(vec![Err(FallbackReason::Transient); count]),
        result => result,
    }
}

impl JudgmentOutlet for Detached {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let (own, count) = (Cancel::default(), request.questions.len());
            detach(self.0.judge(request, &own), count, &own, cancel).await
        })
    }

    fn judge_while<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let (own, count) = (Cancel::default(), request.questions.len());
            let standing = || standing();
            let call = self.0.judge_while(request, &standing, &own);
            detach(call, count, &own, cancel).await
        })
    }
}

/// Notices whether every question was answered. Doubt is an answer. A judge
/// that is down, late or out of budget gives none.
pub struct Watched<'a>(&'a dyn JudgmentOutlet, OnceLock<Missing>);

/// Why a question has no answer. Holds no text of the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    Answer(FallbackReason),
    Batch(JudgmentError),
}

impl<'a> Watched<'a> {
    pub fn new(outlet: &'a dyn JudgmentOutlet) -> Self {
        Self(outlet, OnceLock::new())
    }

    pub fn answered(&self) -> bool {
        self.missing().is_none()
    }

    /// The first cause, for the host's own log.
    pub fn missing(&self) -> Option<Missing> {
        self.1.get().copied()
    }
}

impl JudgmentOutlet for Watched<'_> {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let answers = self.0.judge(request, cancel).await;
            let missing = match &answers {
                Err(error) => Some(Missing::Batch(*error)),
                Ok(answers) => answers.iter().find_map(|answer| match answer {
                    Ok(_) | Err(FallbackReason::LowConfidence) => None,
                    Err(reason) => Some(Missing::Answer(*reason)),
                }),
            };
            if let Some(missing) = missing {
                let _ = self.1.set(missing);
            }
            answers
        })
    }
}

async fn standing(seat: &dyn Commit, sources: &[SourceRef]) -> bool {
    psyche_runtime::host::fallen(seat, sources)
        .await
        .is_ok_and(|gone| gone.is_empty())
}

impl JudgmentHost for Snapshot {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.scope && self.health.cause().is_none()
    }

    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(standing(self.seat.as_ref(), &self.sources))
    }

    fn record(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt) {
        if receipt
            .outcomes
            .as_ref()
            .is_ok_and(|o| o.iter().any(Result::is_ok))
        {
            self.alerted.store(false, Ordering::Relaxed);
        }
        // The shared budget has already journaled the actual charge.
        if let Some(observer) = &self.observer {
            observer.receipt(scope, receipt);
        }
    }

    fn alert_and_stop(&self, _: &JudgmentScope) {
        if !self.alerted.swap(true, Ordering::Relaxed) {
            (self.report)(self.outage);
        }
    }
}

impl Route {
    /// `outage` tells the person what goes on without the judge.
    pub fn new(
        provider: Arc<dyn JudgmentProvider>,
        key: &SessionKey,
        (budget, hidden): (Arc<dyn Allowance>, Vec<String>),
        observer: Option<Arc<dyn JudgmentObserver>>,
        seat: Arc<dyn Commit>,
        (outage, report): (&'static str, Report),
    ) -> Self {
        // Workers may start before the first recall snapshot.
        budget.reserve_judgments();
        Self {
            key: key.clone(),
            provider,
            budget,
            hidden,
            observer,
            seat,
            health: OnceLock::new(),
            outage,
            report,
            alerted: Arc::default(),
        }
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    /// Give the route the health of the one run it serves, before any snapshot.
    pub fn bind(&self, health: RunHealth) {
        self.health.set(health).expect("one opening per route");
    }

    /// Only a run that is still healthy and sources that still stand count.
    pub fn snapshot(
        &self,
        visibility: String,
        revision: u64,
        now: At,
        deadline: At,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, impl JudgmentOutlet + use<>) {
        let scope = JudgmentScope {
            owner: self.key.owner.clone(),
            visibility_scope: visibility,
            reference_timestamp: now,
            source_revision: revision,
            model_path: self.provider.model_path().into(),
            deadline,
        };
        let host = Snapshot {
            scope: scope.clone(),
            health: self.health.get().expect("bound before opening").clone(),
            observer: self.observer.clone(),
            seat: self.seat.clone(),
            sources,
            alerted: self.alerted.clone(),
            outage: self.outage,
            report: self.report.clone(),
        };
        let runner = JudgmentRunner::new(Some(self.provider.clone()), Arc::new(host))
            .with_budget(self.budget.clone())
            .with_hidden(self.hidden.clone());
        (scope, Detached(runner))
    }
}

/// One question to the background model. Its metered gateway journals the
/// charge and it never reports an outage, so there is nothing to record or stop.
struct Occasion {
    scope: JudgmentScope,
    seat: Arc<dyn Commit>,
    sources: Vec<SourceRef>,
}

impl JudgmentHost for Occasion {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.scope
    }

    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(standing(self.seat.as_ref(), &self.sources))
    }

    fn record(&self, _: &JudgmentScope, _: &JudgmentReceipt) {}

    fn alert_and_stop(&self, _: &JudgmentScope) {}
}

/// Who answers questions that no turn waits for: the product's dedicated judge
/// or, without one, the background model.
#[derive(Clone)]
pub enum Judge {
    Dedicated(Arc<Route>),
    Model {
        judge: Arc<dyn JudgmentProvider>,
        hidden: Vec<String>,
        seat: Arc<dyn Commit>,
        owner: Owner,
    },
}

impl Judge {
    /// One snapshot of the sources. Withdrawing any of them voids the answer.
    pub fn snapshot(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        let now = crate::background::wall();
        let after = |ms| At(now.0.saturating_add(ms));
        match self {
            Self::Dedicated(route) => {
                let (scope, runner) =
                    route.snapshot(visibility, now.0, now, after(10_000), sources);
                (scope, Box::new(runner))
            }
            Self::Model {
                judge,
                hidden,
                seat,
                owner,
            } => {
                let scope = JudgmentScope {
                    owner: owner.clone(),
                    visibility_scope: visibility,
                    reference_timestamp: now,
                    source_revision: now.0,
                    model_path: judge.model_path().into(),
                    deadline: after(judge.time_limit_ms()),
                };
                let host = Occasion {
                    scope: scope.clone(),
                    seat: seat.clone(),
                    sources,
                };
                let runner = JudgmentRunner::new(Some(judge.clone()), Arc::new(host))
                    .with_hidden(hidden.clone());
                (scope, Box::new(Detached(runner)))
            }
        }
    }
}
