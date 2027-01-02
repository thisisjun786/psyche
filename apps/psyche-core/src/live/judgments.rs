// SPDX-License-Identifier: AGPL-3.0-only
//! What the agent asks its judge: which memories fit and whether to speak first.
use super::*;
use psys_cognition::mind::recall::TypedJudge;
pub(crate) use psys_kit::judgments::{CONFIDENCE, Judge};
use psys_kit::judgments::{Route, Witness};
use psys_model::{
    judgment::{FailoverJudge, JudgmentGateway},
    stencil::Notice,
};
use psys_outlets::{BoxFuture, judgment::JudgmentProvider, receipt::Receipts};
use psys_types::{
    Cancel,
    judgment::{JudgmentQuestion, JudgmentResponse, ProviderError},
};
use std::num::NonZeroUsize;

const OUTAGE: &str = "The judgment server (PSYCHE_JUDGMENT_URL) failed three times in a row. \
     The conversation goes on without it, and nothing is said unprompted \
     until it answers again.";

pub(super) fn route(
    (gateway, receipts): (JudgmentGateway, Receipts),
    key: &SessionKey,
    tiers: &tiers::Tiers,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    witness: Option<Arc<Witness>>,
) -> Route {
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

/// Takes the place of the background model where its calls are not worth it.
struct Nobody;

impl JudgmentProvider for Nobody {
    fn model_path(&self) -> &'static str {
        "nobody"
    }
    fn batch_cap(&self) -> NonZeroUsize {
        NonZeroUsize::MAX
    }
    fn send<'a>(
        &'a self,
        _: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(async {
            JudgmentResponse {
                answers: Err(ProviderError::Transient),
                usage: None,
                provenance: Default::default(),
            }
        })
    }
}

pub(super) struct Judges {
    /// The product's dedicated judge or, without one, the background model. An
    /// OMP Pass answers before the background model.
    pub judge: Judge,
    /// The OMP Pass in that judge.
    pub pass: Option<Arc<FailoverJudge>>,
    /// Who reads each answer and each step of a goal. The background model never
    /// does, also not while the pass is away.
    pub adviser: Option<Judge>,
}

/// The judge of spaces that go on without a conversation. As beside one, the background model
/// never takes its place.
pub(super) fn alone(
    tiers: &tiers::Tiers,
    dir: &Path,
    owner: &psys_types::Owner,
    seat: Arc<dyn Commit>,
) -> Result<Option<Judge>, Failure> {
    let (key, receipts) = (
        crate::index::session(owner, "spaces"),
        crate::accessory::receipts(dir, owner),
    );
    let dedicated = JudgmentGateway::from_env();
    if let Some(gateway) = dedicated.map_err(|why| Failure::new(Exit::Config, why))? {
        let route = route((gateway, receipts), &key, tiers, None, seat, None);
        // No run of a conversation can end it.
        route.bind(psys_runtime::RunHealth::new([]));
        return Ok(Some(Judge::Dedicated(Arc::new(route))));
    }
    let Some(cloud) = crate::stencil::pass() else {
        return Ok(None);
    };
    let refusals = crate::stencil::refusals(crate::accessory::savings(dir, &key));
    let judge = cloud.judge(Arc::new(Nobody), tiers.meter.clone(), receipts, &refusals);
    Ok(judge.map(|judge| Judge::Model {
        judge,
        seat,
        owner: owner.clone(),
        witness: None,
    }))
}

pub(super) fn judge(
    dedicated: Option<Arc<Route>>,
    (tiers, opening, receipts, refusals): (&tiers::Tiers, &Opening, Receipts, &Notice),
    seat: Arc<dyn Commit>,
    owner: psys_types::Owner,
    witness: Option<Arc<Witness>>,
) -> Judges {
    if let Some(route) = dedicated {
        let judge = Judge::Dedicated(route);
        return Judges {
            adviser: Some(judge.clone()),
            judge,
            pass: None,
        };
    }
    let usual = tiers.judge(&owner, &opening.model, opening.max_output);
    let cloud = crate::stencil::pass();
    let on_pass = |last| {
        let cloud = cloud.as_ref()?;
        cloud.judge(last, tiers.meter.clone(), receipts.clone(), refusals)
    };
    let pass = on_pass(usual.clone());
    let asking = |judge| Judge::Model {
        judge,
        seat: seat.clone(),
        owner: owner.clone(),
        witness: witness.clone(),
    };
    Judges {
        judge: asking(match &pass {
            Some(pass) => pass.clone(),
            None => usual,
        }),
        adviser: on_pass(Arc::new(Nobody)).map(|judge| asking(judge)),
        pass,
    }
}
