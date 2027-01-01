// SPDX-License-Identifier: AGPL-3.0-only
//! Who could do a step of a goal. When the person starts one, the judge looks at
//! the steps that are left and at the roles that a child can have here, and the
//! conversation is told what it suggests. The model still chooses whether and
//! how to delegate, and every call meets the same questions as without it.
use super::{judgments::Judge, routes};
use crate::completion::{
    self,
    advice::{Advice, Effort, Policy, Shape, Tier, Worker},
};
use psys_harness::{Ledger, State};
use psys_runtime::{ChildModel, WorkerSpec};
use psys_types::{Cancel, Item, Opening};
use std::{collections::BTreeSet, fmt::Write as _, sync::Arc, time::Duration};

/// The person waits for the answer to their command.
const TIMEOUT: Duration = Duration::from_secs(2);
/// The name of staying with the conversation's own model.
const OWN: &str = "own";

pub(crate) struct Placer {
    pub judge: Judge,
    pub choose: Arc<ChildModel>,
    /// As the conversation opened.
    pub opening: Opening,
}

/// The unfinished steps with what they still wait for. Only names and edges go
/// to the judge.
fn rest(ledger: &Ledger) -> completion::Goal {
    let open: BTreeSet<_> = (ledger.states().into_iter())
        .filter(|(_, state)| !matches!(state, State::Done | State::Skipped(_)))
        .map(|(id, _)| id.to_owned())
        .collect();
    let steps = ledger.plan().steps.iter();
    let steps = steps.filter(|step| open.contains(&step.id)).map(|step| {
        let needs: BTreeSet<_> = step.needs.iter().filter(|id| open.contains(*id)).collect();
        let requires: Vec<_> = needs.into_iter().cloned().collect();
        let mut parts: Vec<_> = requires
            .iter()
            .cloned()
            .map(completion::Part::Use)
            .collect();
        parts.push(completion::Part::Text(String::new()));
        completion::Step {
            id: step.id.clone(),
            requires,
            parts,
            send_to: None,
        }
    });
    completion::Goal {
        steps: steps.collect(),
    }
}

/// How much one role weighs against another. No price is known here.
const fn weight(tier: Tier) -> u64 {
    match tier {
        Tier::Lightweight => 1,
        Tier::Standard => 2,
        Tier::Complex => 3,
    }
}

fn words(advice: &Advice<'_>, step: &str) -> Option<String> {
    // Without an answer of the judge everything stays as it is.
    let of = advice.steps.get(step).filter(|_| advice.judged)?;
    let effort = match of.effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
    };
    let who = match of.worker.id {
        OWN => "no role, so this conversation's model".to_owned(),
        role => format!("role `{role}` ({})", of.worker.model),
    };
    let mut text = format!("Suggestion for a child on {step}: {who}, effort {effort}.");
    if advice.shape == Shape::Parallel {
        text.push_str(" Steps that do not wait for one another can run at the same time.");
    }
    let _ = write!(
        text,
        " It is only advice. It starts and permits nothing, and another choice is as good."
    );
    Some(text)
}

impl Placer {
    /// One line about `step`, or none if the judge has no clear opinion.
    pub async fn suggest(
        &self,
        goal: &str,
        ledger: &Ledger,
        step: &str,
        items: &[Item],
    ) -> Option<String> {
        // The person may have changed the model since. Delegation asks the same way.
        let opening = psys_runtime::current_opening(&self.opening, items);
        let roles: Vec<_> = routes::weights()
            .filter_map(|(role, work, tier)| {
                let mut spec = WorkerSpec::new(role, work);
                spec.role = Some(role.into());
                let chosen = (self.choose)(&opening, &spec).ok()?;
                // A role without a model of its own here adds no choice.
                let other = chosen.connection.is_some() || chosen.model != opening.model;
                other.then_some((role, work, tier, chosen.model))
            })
            .collect();
        let own = Worker {
            id: OWN,
            role: "the model of this conversation, for any work",
            model: &opening.model,
            tier: Tier::Standard,
            cost: weight(Tier::Standard),
            external: false,
        };
        let roles = roles.iter().map(|(role, work, tier, model)| Worker {
            id: role,
            role: work,
            model,
            tier: *tier,
            cost: weight(*tier),
            external: false,
        });
        let pool: Vec<_> = std::iter::once(own).chain(roles).collect();
        let (scope, outlet) = self.judge.snapshot(format!("goal/{goal}"), vec![]);
        let policy = Policy {
            pool: &pool,
            budget: None,
            timeout: TIMEOUT,
        };
        let advice = rest(ledger)
            .advise(policy, Some((outlet.as_ref(), scope)), &Cancel::default())
            .await;
        words(&advice.ok()??, step)
    }
}
