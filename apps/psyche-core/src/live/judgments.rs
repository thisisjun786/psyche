// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One product route and budget per session. A new runner binds each snapshot.
use super::*;
use psyche_behavior::advice::{Advice, CANDIDATE_LIMIT, Candidate, Materials, Passage, Turn};
use psyche_cognition::mind::recall::TypedJudge;
use psyche_model::{budget::Budget, judgment::JudgmentGateway};
use psyche_outlets::{
    Cancel,
    judgment::{JudgmentProvider, JudgmentScope},
};
use psyche_runtime::{
    RunHealth,
    advice::{TurnEvidence, TurnObserver},
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};

const CONFIDENCE: f32 = 0.7;

/// Private host callbacks. Never append these to the conversation or treat
/// a suggestion as approval. Return promptly without blocking the writer.
pub trait JudgmentObserver: Send + Sync {
    fn receipt(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
    fn recommendation(&self, scope: &JudgmentScope, advice: &Advice<'_>);
}

pub(super) struct Route {
    key: SessionKey,
    gateway: Arc<JudgmentGateway>,
    budget: Arc<Budget>,
    hidden: Vec<String>,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    health: OnceLock<RunHealth>,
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
}

impl JudgmentHost for Snapshot {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.scope && self.health.cause().is_none()
    }

    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(async {
            psyche_runtime::host::fallen(self.seat.as_ref(), &self.sources)
                .await
                .is_ok_and(|gone| gone.is_empty())
        })
    }

    fn record(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt) {
        // The shared budget has already journaled the actual charge.
        if let Some(observer) = &self.observer {
            observer.receipt(scope, receipt);
        }
    }

    fn alert_and_stop(&self, _: &JudgmentScope) {
        self.health.stop(Module::Gateway);
    }
}

impl Route {
    pub(super) fn new(
        gateway: JudgmentGateway,
        key: &SessionKey,
        tiers: &tiers::Tiers,
        observer: Option<Arc<dyn JudgmentObserver>>,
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
            seat,
            health: OnceLock::new(),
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
    ) -> (JudgmentScope, JudgmentRunner) {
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
        };
        let runner = JudgmentRunner::new(Some(self.gateway.clone()), Arc::new(host))
            .with_budget(self.budget.clone())
            .with_hidden(self.hidden.clone());
        (scope, runner)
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
                && let Some(observer) = &self.observer
                && !cancel.is_cancelled()
                && turn.health.cause().is_none()
                && Wall.now() < scope.deadline
            {
                observer.recommendation(&scope, &advice);
            }
        })
    }
}
