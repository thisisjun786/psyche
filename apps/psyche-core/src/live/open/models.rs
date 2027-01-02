// SPDX-License-Identifier: AGPL-3.0-only
//! The connections of this conversation and the judge beside them.
use super::{conversation::Conversation, settings::Settings, storage::Storage, *};
use crate::{calls::Plan, pieria::host::Bench};
use judgments::{Judge, Judges};
use psys_model::{judgment::FailoverJudge, stencil::Notice};
use psys_outlets::receipt::{Receipts, Savings};

pub(super) struct Models {
    pub affinity: String,
    pub windows: crate::windows::Windows,
    /// Follows a report that a model did not answer.
    pub advice: String,
    pub tiers: Arc<tiers::Tiers>,
    pub switch: Arc<switch::Switch>,
    /// The note of the connection in use.
    pub via: switch::Via,
    pub shift: crate::clotho::Shift,
    pub savings: Savings,
    pub refusals: Notice,
    /// What the services beside the conversation were sent.
    pub lanes: Receipts,
    /// The dedicated judge, which the product names.
    pub judgments: Option<Arc<psys_kit::judgments::Route>>,
    pub recalled: Option<crate::corpus::recall::Recall>,
    pub bench: Bench,
    pub pass: Option<Arc<FailoverJudge>>,
    /// Who reads each answer and each step of a goal.
    pub adviser: Option<Judge>,
}

pub(super) fn connect(
    ask: Ask,
    settings: &mut Settings,
    store: &Storage,
    talk: &Conversation,
    writer: &Locked,
    (calls, plan): (Calls, Plan),
) -> Result<Models, Failure> {
    let dir = ask.dir;
    let Storage { db, key, seat, .. } = store;
    let (exclusions, opening) = (&talk.exclusions, &talk.start.opening);
    let affinity = affinity(dir, &opening.affinity.name)?;
    let windows = settings.windows.through(plan.chat.as_ref());
    let advice = plan.advice();
    let tiers = Arc::new(tiers::Tiers::open(dir, plan, &affinity)?);
    let witness = store.collection.as_ref();
    let witness = witness.map(|all| all.witness(key, &talk.items, db));
    let recalled = (witness.clone()).map(|witness| crate::corpus::recall::Recall {
        witness,
        key: key.clone(),
    });
    let lanes = crate::accessory::receipts(dir, &key.owner);
    let judgments = settings.dedicated.take().map(|gateway| {
        Arc::new(judgments::route(
            (gateway, lanes.clone()),
            key,
            &tiers,
            ask.app.judgments.clone(),
            seat.clone(),
            witness.clone(),
        ))
    });
    // Every connection of this session gets the same guidance and leaves
    // out the same private details.
    let wrap = {
        let (exclusions, db, key) = (exclusions.clone(), db.clone(), key.clone());
        let affinity = opening.affinity.clone();
        move |gateway| {
            let model = psys_kit::children::ChildGuidance {
                gateway,
                parent: affinity.clone(),
            };
            let model = exclusions.wrap(affinity.clone(), db.clone(), key.clone(), model);
            Arc::new(model) as Arc<dyn psys_outlets::model::Model>
        }
    };
    let switch = Arc::new(switch::Switch::new(
        (settings.calls.clone(), calls),
        tiers.clone(),
        opening,
        &affinity,
        windows.clone(),
        Box::new(wrap),
    ));
    writer.via.set(switch.now().name());
    let windows = {
        let switch = switch.clone();
        windows.following(move || switch.now().provider())
    };
    let shift = ask.options.world_at;
    let shift = shift.map(|at| crate::clotho::Shift::to(At(at), Wall.now()));
    let savings = crate::accessory::savings(dir, key);
    let refusals = crate::stencil::refusals(savings.clone());
    let Judges {
        judge,
        pass,
        adviser,
    } = judgments::judge(
        judgments.clone(),
        (&tiers, opening, lanes.clone(), &refusals),
        seat.clone(),
        key.owner.clone(),
        witness,
    );
    Ok(Models {
        affinity,
        windows,
        advice,
        tiers,
        switch,
        via: writer.via.clone(),
        shift: shift.unwrap_or_default(),
        savings,
        refusals,
        lanes,
        judgments,
        recalled,
        bench: Bench {
            judge,
            last: Default::default(),
        },
        pass,
        adviser,
    })
}
