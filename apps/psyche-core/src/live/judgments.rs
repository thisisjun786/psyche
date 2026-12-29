// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One product route and budget per session. A new runner binds each snapshot.
use super::*;
use crate::{protocol::Event, session::Input};
use psyche_behavior::advice::{
    Action, Advice, CANDIDATE_LIMIT, Candidate, Decision, Materials, Passage, Reason, Turn,
};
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
    advice::{TurnEvidence, TurnObserver},
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};

pub(crate) const CONFIDENCE: f32 = 0.7;

/// Private host callbacks. Never append these to the conversation or treat
/// a suggestion as approval. Return promptly without blocking the writer.
pub trait JudgmentObserver: Send + Sync {
    fn receipt(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
    fn recommendation(&self, scope: &JudgmentScope, advice: &Advice<'_>);
}

pub(crate) struct Route {
    key: SessionKey,
    gateway: Arc<JudgmentGateway>,
    budget: Arc<Budget>,
    hidden: Vec<String>,
    observer: Option<Arc<dyn JudgmentObserver>>,
    /// Where the person's screen shows suggestions, if the product asks.
    actions: Option<SyncSender<Input>>,
    seat: Arc<dyn Commit>,
    health: OnceLock<RunHealth>,
    /// Whether the person has been told about the current outage.
    alerted: Arc<AtomicBool>,
    skills: Vec<psyche_method::Pinned>,
    /// The registered delegation tool, if this session has one.
    delegate: Option<psyche_types::Tool>,
}

struct Snapshot {
    scope: JudgmentScope,
    health: RunHealth,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    sources: Vec<SourceRef>,
    alerted: Arc<AtomicBool>,
}

/// Judgments only advise. A judge that is down may cost a suggestion, but it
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
                 The conversation goes on without its suggestions, and nothing is said unprompted \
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
        (observer, actions): (Option<Arc<dyn JudgmentObserver>>, Option<SyncSender<Input>>),
        seat: Arc<dyn Commit>,
        advise: bool,
        opening: &Opening,
    ) -> Self {
        // Workers may start before the first recall or turn snapshot.
        tiers.budget.reserve_judgments();
        let mut skills = vec![];
        if advise {
            let library = psyche_method::Library::default();
            skills = library
                .catalog("conversation")
                .into_iter()
                .filter_map(|s| library.select("conversation", &s.name).ok())
                .take(CANDIDATE_LIMIT)
                .collect();
        }
        Self {
            key: key.clone(),
            gateway: Arc::new(gateway),
            budget: tiers.budget.clone(),
            hidden: tiers.hidden.clone(),
            observer,
            actions,
            seat,
            health: OnceLock::new(),
            alerted: Arc::default(),
            skills,
            delegate: opening
                .tools
                .iter()
                .find(|tool| tool.name == "delegate")
                .cloned(),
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

    /// Never wait for a slow screen. A lost suggestion costs nothing.
    fn suggest(&self, run: psyche_types::RunId, decision: &Decision<'_>) {
        let Some(events) = &self.actions else { return };
        let (action, target) = match decision.action {
            Action::Silence => return,
            Action::Reply => ("reply", None),
            Action::Clarify => ("clarify", None),
            Action::ProposeVerifiedSkill(id) => ("propose_skill", Some(id)),
            Action::ProposeRegisteredDelegation(id) => ("propose_delegation", Some(id)),
        };
        let reason = match decision.reason {
            Reason::AnswerReady => "answer_ready",
            Reason::MissingDetail => "missing_detail",
            Reason::SkillFits => "skill_fits",
            Reason::DelegateFits => "delegate_fits",
            _ => return,
        };
        let _ = events.try_send(Input::live(Event::Action {
            run: run.0.to_string(),
            action: action.into(),
            target: target.map(str::to_owned),
            reason: reason.into(),
        }));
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

impl TurnObserver for Route {
    fn observe<'a>(&'a self, turn: TurnEvidence<'a>, cancel: &'a Cancel) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if turn.context.session != &self.key || cancel.is_cancelled() {
                return;
            }
            let now = Wall.now();
            let (scope, runner) = self.snapshot(
                format!("turn/{}", self.key.name),
                turn.context.through,
                now,
                At(now.0.saturating_add(1400)),
                turn.sources,
            );
            let skills: Vec<_> = self
                .skills
                .iter()
                .map(|skill| Candidate {
                    id: &skill.summary().name,
                    summary: &skill.summary().description,
                    detail: skill.body(),
                })
                .collect();
            let delegates: Vec<_> = self
                .delegate
                .iter()
                .map(|tool| Candidate {
                    id: &tool.name,
                    summary: &tool.about,
                    detail: &tool.schema.0,
                })
                .collect();
            let ids: Vec<_> = (0..turn.notes.len()).map(|n| n.to_string()).collect();
            let passages: Vec<_> = turn
                .notes
                .iter()
                .zip(&ids)
                .map(|(note, id)| Passage {
                    id,
                    text: &note.text,
                })
                .collect();
            let input = Turn {
                evidence: turn.words,
                quiet: false,
                skill: None,
                delegate: None,
                verified_skills: &skills.iter().map(|s| s.id).collect::<Vec<_>>(),
                registered_delegates: &delegates.iter().map(|d| d.id).collect::<Vec<_>>(),
                min_confidence: CONFIDENCE,
            };
            let materials = Materials {
                passages: &passages,
                skills: &skills,
                delegates: &delegates,
            };
            if let Ok(advice) = input
                .advise(&materials, &runner, scope.clone(), cancel)
                .await
                && !cancel.is_cancelled()
                && turn.health.cause().is_none()
                && Wall.now() < scope.deadline
            {
                if let Some(observer) = &self.observer {
                    observer.recommendation(&scope, &advice);
                }
                self.suggest(turn.context.run, &advice.decision);
            }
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
        (tiers, model): (&tiers::Tiers, &str),
        seat: Arc<dyn Commit>,
        owner: psyche_types::Owner,
    ) -> Self {
        match dedicated {
            Some(route) => Self::Dedicated(route),
            None => {
                let (judge, hidden) = (tiers.judge(model), tiers.hidden.clone());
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

    /// Whether something the agent would say unprompted fits now. It has
    /// nothing to propose, so only a reply can speak. `None` means that
    /// nobody answered.
    pub async fn contact(
        &self,
        session: &str,
        evidence: &str,
        sources: Vec<SourceRef>,
        cancel: &Cancel,
    ) -> Option<(Action<'static>, Reason)> {
        let (scope, outlet) = self.snapshot(format!("contact/{session}"), sources);
        let turn = Turn {
            evidence,
            quiet: false,
            skill: None,
            delegate: None,
            verified_skills: &[],
            registered_delegates: &[],
            min_confidence: CONFIDENCE,
        };
        let watched = Watched::new(outlet.as_ref());
        let decision = turn.decide(&watched, scope, cancel).await.ok()?;
        if !watched.answered() {
            return None;
        }
        let Decision { action, reason } = decision;
        let action = match action {
            Action::Reply => Action::Reply,
            Action::Clarify => Action::Clarify,
            _ => Action::Silence,
        };
        Some((action, reason))
    }
}
