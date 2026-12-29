// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One product route and budget per session. A new runner binds each snapshot.
use super::*;
use psyche_behavior::advice::{Decision, speak_first};
use psyche_cognition::mind::recall::TypedJudge;
use psyche_model::{
    budget::Budget,
    judgment::{JudgmentGateway, ModelJudge},
};
use psyche_outlets::{
    Cancel,
    judgment::{
        FallbackReason, JudgmentBatchRequest, JudgmentError, JudgmentOutcome, JudgmentOutlet,
        JudgmentProvider, JudgmentScope, SourceCheck,
    },
};
use psyche_runtime::{
    RunHealth,
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};

pub(crate) const CONFIDENCE: f32 = 0.7;

/// Private host callback. Never append these to the conversation. Return
/// promptly without blocking the writer.
pub trait JudgmentObserver: Send + Sync {
    fn receipt(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
}

pub(crate) struct Route {
    key: SessionKey,
    gateway: Arc<JudgmentGateway>,
    budget: Arc<Budget>,
    hidden: Vec<String>,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    health: OnceLock<RunHealth>,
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
pub(crate) struct Watched<'a>(&'a dyn JudgmentOutlet, AtomicBool);

impl<'a> Watched<'a> {
    pub fn new(outlet: &'a dyn JudgmentOutlet) -> Self {
        Self(outlet, AtomicBool::new(true))
    }

    pub fn answered(&self) -> bool {
        self.1.load(Ordering::Relaxed)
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
            let whole = answers.as_ref().is_ok_and(|answers| {
                answers
                    .iter()
                    .all(|a| matches!(a, Ok(_) | Err(FallbackReason::LowConfidence)))
            });
            self.1.fetch_and(whole, Ordering::Relaxed);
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
            eprintln!(
                "psyche: The judgment server (PSYCHE_JUDGMENT_URL) failed three times in a row. \
                 The conversation goes on without it, and nothing is said unprompted \
                 until it answers again."
            );
        }
    }
}

impl Route {
    pub(super) fn new(
        gateway: JudgmentGateway,
        key: &SessionKey,
        tiers: &tiers::Tiers,
        observer: Option<Arc<dyn JudgmentObserver>>,
        seat: Arc<dyn Commit>,
    ) -> Self {
        // Workers may start before the first recall snapshot.
        tiers.budget.reserve_judgments();
        Self {
            key: key.clone(),
            gateway: Arc::new(gateway),
            budget: tiers.budget.clone(),
            hidden: tiers.hidden.clone(),
            observer,
            seat,
            health: OnceLock::new(),
            alerted: Arc::default(),
        }
    }

    pub(super) fn bind(&self, health: RunHealth) {
        self.health.set(health).expect("one opening per route");
    }

    fn snapshot(
        &self,
        visibility: String,
        revision: u64,
        now: At,
        deadline: At,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Detached) {
        let scope = JudgmentScope {
            owner: self.key.owner.clone(),
            visibility_scope: visibility,
            reference_timestamp: now,
            source_revision: revision,
            model_path: self.gateway.model_path().into(),
            deadline,
        };
        let host = Snapshot {
            scope: scope.clone(),
            health: self.health.get().expect("bound before opening").clone(),
            observer: self.observer.clone(),
            seat: self.seat.clone(),
            sources,
            alerted: self.alerted.clone(),
        };
        let runner = JudgmentRunner::new(Some(self.gateway.clone()), Arc::new(host))
            .with_budget(self.budget.clone())
            .with_hidden(self.hidden.clone());
        (scope, Detached(runner))
    }

    pub(super) fn attach(self: &Arc<Self>, engine: Mind) -> Mind {
        let route = self.clone();
        engine.with_live_judge(move |input, cx, mark, visibility| {
            if input.owner != route.key.owner || input.session != route.key.name {
                return None;
            }
            let (scope, runner) = route.snapshot(
                format!(
                    "recall/{}/{}/{visibility:?}",
                    input.session, mark.withdrawal
                ),
                mark.record,
                cx.now,
                cx.deadline,
                // Recall passes its own sources with each request.
                vec![],
            );
            Some(TypedJudge::new(
                Arc::new(runner),
                scope,
                visibility,
                CONFIDENCE,
            ))
        })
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
pub(crate) enum Judge {
    Dedicated(Arc<Route>),
    Model {
        judge: Arc<ModelJudge>,
        hidden: Vec<String>,
        seat: Arc<dyn Commit>,
        owner: psyche_types::Owner,
    },
}

impl Judge {
    pub(super) fn new(
        dedicated: Option<Arc<Route>>,
        (tiers, opening): (&tiers::Tiers, &Opening),
        seat: Arc<dyn Commit>,
        owner: psyche_types::Owner,
    ) -> Self {
        match dedicated {
            Some(route) => Self::Dedicated(route),
            None => {
                let judge = tiers.judge(&opening.model, opening.max_output);
                let hidden = tiers.hidden.clone();
                Self::Model {
                    judge,
                    hidden,
                    seat,
                    owner,
                }
            }
        }
    }

    /// One snapshot of the sources. Withdrawing any of them voids the answer.
    pub fn snapshot(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        let now = Wall.now();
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

    /// Whether something the agent would say unprompted fits now. Only a reply
    /// speaks. `None` means that nobody answered.
    pub async fn contact(
        &self,
        session: &str,
        evidence: &str,
        sources: Vec<SourceRef>,
        cancel: &Cancel,
    ) -> Option<Decision<'static>> {
        let (scope, outlet) = self.snapshot(format!("contact/{session}"), sources);
        let watched = Watched::new(outlet.as_ref());
        let decision = speak_first(&watched, scope, evidence, CONFIDENCE, cancel)
            .await
            .ok()?;
        watched.answered().then_some(decision)
    }
}
