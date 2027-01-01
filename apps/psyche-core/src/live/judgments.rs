// SPDX-License-Identifier: AGPL-3.0-only
//! What the agent asks its judge: which memories fit and whether to speak first.
use super::*;
use psys_cognition::mind::recall::TypedJudge;
pub(crate) use psys_kit::judgments::{CONFIDENCE, Judge};
use psys_kit::judgments::{Route, Witness};
use psys_model::judgment::{FailoverJudge, JudgmentGateway};

const OUTAGE: &str = "The judgment server (PSYCHE_JUDGMENT_URL) failed three times in a row. \
     The conversation goes on without it, and nothing is said unprompted \
     until it answers again.";

pub(super) fn route(
    gateway: JudgmentGateway,
    key: &SessionKey,
    tiers: &tiers::Tiers,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    witness: Option<Arc<Witness>>,
) -> Route {
    let receipts = books::judgments(tiers.receipts.clone(), key.owner.clone());
    Route::new(
        Arc::new(gateway.reporting("judgment".into(), Arc::new(Wall), receipts)),
        key,
        tiers.meter.clone(),
        observer,
        seat,
        (OUTAGE, crate::report()),
    )
    .witnessed(witness)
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

/// The product's dedicated judge or, without one, the background model. An OMP
/// Pass answers before the background model and is returned as well.
pub(super) fn judge(
    dedicated: Option<Arc<Route>>,
    (tiers, opening): (&tiers::Tiers, &Opening),
    seat: Arc<dyn Commit>,
    owner: psys_types::Owner,
    witness: Option<Arc<Witness>>,
) -> (Judge, Option<Arc<FailoverJudge>>) {
    if let Some(route) = dedicated {
        return (Judge::Dedicated(route), None);
    }
    let usual = tiers.judge(&owner, &opening.model, opening.max_output);
    let pass = crate::stencil::pass();
    let receipts = books::judgments(tiers.receipts.clone(), owner.clone());
    let pass = pass.and_then(|pass| pass.judge(usual.clone(), tiers.meter.clone(), receipts));
    let judge = Judge::Model {
        judge: match &pass {
            Some(pass) => pass.clone(),
            None => usual,
        },
        seat,
        owner,
        witness,
    };
    (judge, pass)
}
