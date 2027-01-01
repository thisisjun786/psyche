// SPDX-License-Identifier: AGPL-3.0-only
//! Advice from a judge that must never stop a conversation. One product route
//! and budget serve a session. A new runner binds each snapshot.
use crate::Report;
use psys_outlets::{
    BoxFuture, Cancel,
    budget::Allowance,
    commit::Commit,
    judgment::{
        FallbackReason, JudgmentBatchRequest, JudgmentError, JudgmentOutcome, JudgmentOutlet,
        JudgmentProvider, JudgmentScope, SourceCheck,
    },
};
use psys_runtime::{
    RunHealth,
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};
use psys_types::{At, BudgetStop, Owner, SessionKey, SourceRef};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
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

/// How soon to ask for the slot again. One judgment takes about a second.
const SLOT_MS: u64 = 25;

/// One judgment of a session is sent at a time. A question that finds another one on its way was
/// neither sent nor answered, so taking that for an outage would lose whatever it was asked for.
/// No turn waits for these questions, so they wait here for the slot until their own deadline.
struct Patient<J>(J);

const TAKEN: JudgmentOutcome = Err(FallbackReason::BudgetDeferred(BudgetStop::Busy));

impl<J: JudgmentOutlet> JudgmentOutlet for Patient<J> {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = self.0.judge(request.clone(), cancel).await?;
            while answers.contains(&TAKEN) {
                let deadline = request.questions[0].scope.deadline;
                if crate::background::wall() >= deadline {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(JudgmentError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(SLOT_MS)) => {}
                }
                // What an earlier part of the batch was told stays, and is not paid for twice.
                let open = answers.iter().zip(&request.questions);
                let open = open.filter(|(answer, _)| **answer == TAKEN);
                let questions = open.map(|(_, question)| question.clone()).collect();
                let more = self
                    .0
                    .judge(JudgmentBatchRequest { questions }, cancel)
                    .await?;
                let open = answers.iter_mut().filter(|answer| **answer == TAKEN);
                open.zip(more).for_each(|(answer, new)| *answer = new);
            }
            Ok(answers)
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
    psys_runtime::host::fallen(seat, sources)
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
        budget: Arc<dyn Allowance>,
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
            .with_budget(self.budget.clone());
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
        seat: Arc<dyn Commit>,
        owner: Owner,
    },
}

impl Judge {
    /// One snapshot of the sources. Withdrawing any of them voids the answer. A question waits
    /// for its turn while another judgment of the session is on its way.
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
                (scope, Box::new(Patient(runner)))
            }
            Self::Model { judge, seat, owner } => {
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
                let runner = JudgmentRunner::new(Some(judge.clone()), Arc::new(host));
                (scope, Box::new(Patient(Detached(runner))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::judgment::{Judgment, JudgmentQuestion, Primitive};
    use std::sync::Mutex;

    /// Serves `served` questions of each batch and finds the slot taken for the others.
    struct Slot {
        served: Mutex<Vec<usize>>,
        seen: Mutex<Vec<Vec<u64>>>,
    }

    impl Slot {
        fn new(served: &[usize]) -> Patient<Self> {
            Patient(Self {
                served: Mutex::new(served.iter().rev().copied().collect()),
                seen: Mutex::default(),
            })
        }
    }

    impl JudgmentOutlet for Slot {
        fn judge<'a>(
            &'a self,
            request: JudgmentBatchRequest,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Answers> {
            request.validate().unwrap();
            let served = self.served.lock().unwrap().pop().unwrap_or(0);
            let ids: Vec<_> = request.questions.iter().map(|q| q.id).collect();
            let answers = ids.iter().enumerate().map(|(at, id)| match at < served {
                true => Ok(Judgment::Noul {
                    yes: *id as f32 / 10.0,
                }),
                false => TAKEN,
            });
            let answers = answers.collect();
            self.seen.lock().unwrap().push(ids);
            Box::pin(async { Ok(answers) })
        }
    }

    fn batch(deadline: At) -> JudgmentBatchRequest {
        let question = |id| JudgmentQuestion {
            id,
            scope: JudgmentScope {
                owner: Owner::new("desk", "person", "agent").unwrap(),
                visibility_scope: "contact/talk".into(),
                reference_timestamp: At(0),
                source_revision: 1,
                model_path: "judge".into(),
                deadline,
            },
            prompt: "Does it fit now?".into(),
            primitive: Primitive::Noul,
            min_confidence: CONFIDENCE,
            depends_on: None,
        };
        JudgmentBatchRequest {
            questions: (1..=3).map(question).collect(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_taken_slot_is_waited_for_and_no_answer_is_asked_for_twice() {
        let slot = Slot::new(&[0, 2, 0, 1]);
        let answers = slot.judge(batch(At(u64::MAX)), &Cancel::default()).await;
        let yes = [0.1, 0.2, 0.3].map(|yes| Ok(Judgment::Noul { yes }));
        assert_eq!(answers, Ok(yes.to_vec()));
        let seen = slot.0.seen.lock().unwrap();
        assert_eq!(*seen, [vec![1, 2, 3], vec![1, 2, 3], vec![3], vec![3]]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_for_the_slot_ends_with_the_deadline_or_the_caller() {
        let slot = Slot::new(&[]);
        let answers = slot.judge(batch(At(0)), &Cancel::default()).await;
        assert_eq!(answers, Ok(vec![TAKEN; 3]));
        let cancel = Cancel::default();
        let (request, stop) = (batch(At(u64::MAX)), cancel.clone());
        let stopping = async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            stop.cancel();
        };
        let (answers, ()) = tokio::join!(slot.judge(request, &cancel), stopping);
        assert_eq!(answers, Err(JudgmentError::Cancelled));
    }
}
