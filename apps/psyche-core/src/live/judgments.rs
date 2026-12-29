// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the agent asks its judge: which memories fit and whether to speak first.
use super::*;
use psyche_behavior::advice::{Decision, speak_first};
use psyche_cognition::mind::recall::TypedJudge;
use psyche_kit::judgments::Route;
pub(crate) use psyche_kit::judgments::{CONFIDENCE, Judge, Watched};
use psyche_model::judgment::JudgmentGateway;
use psyche_outlets::Cancel;

const OUTAGE: &str = "The judgment server (PSYCHE_JUDGMENT_URL) failed three times in a row. \
     The conversation goes on without it, and nothing is said unprompted \
     until it answers again.";

pub(super) fn route(
    gateway: JudgmentGateway,
    key: &SessionKey,
    tiers: &tiers::Tiers,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
) -> Route {
    Route::new(
        Arc::new(gateway),
        key,
        (tiers.budget.clone(), tiers.hidden.clone()),
        observer,
        seat,
        (OUTAGE, crate::report()),
    )
}

pub(super) fn attach(route: &Arc<Route>, engine: Mind) -> Mind {
    let route = route.clone();
    engine.with_live_judge(move |input, cx, mark, visibility| {
        if input.owner != route.key().owner || input.session != route.key().name {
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

/// The product's dedicated judge or, without one, the background model.
pub(super) fn judge(
    dedicated: Option<Arc<Route>>,
    (tiers, opening): (&tiers::Tiers, &Opening),
    seat: Arc<dyn Commit>,
    owner: psyche_types::Owner,
) -> Judge {
    match dedicated {
        Some(route) => Judge::Dedicated(route),
        None => Judge::Model {
            judge: tiers.judge(&owner, &opening.model, opening.max_output),
            hidden: tiers.hidden.clone(),
            seat,
            owner,
        },
    }
}

/// Whether something the agent would say unprompted fits now. Only a reply
/// speaks. `None` means that nobody answered.
pub(crate) async fn contact(
    judge: &Judge,
    session: &str,
    evidence: &str,
    sources: Vec<SourceRef>,
    cancel: &Cancel,
) -> Option<Decision<'static>> {
    let (scope, outlet) = judge.snapshot(format!("contact/{session}"), sources);
    let watched = Watched::new(outlet.as_ref());
    let decision = speak_first(&watched, scope, evidence, CONFIDENCE, cancel).await;
    if let Some(missing) = watched.missing()
        && !cancel.is_cancelled()
    {
        eprintln!("psyche: nobody could judge whether to speak first ({missing:?})");
    }
    decision.ok().filter(|_| watched.answered())
}
