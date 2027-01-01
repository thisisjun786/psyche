// SPDX-License-Identifier: AGPL-3.0-only
//! Lachesis tells a shared room of three or more whether someone has something to add. Clotho
//! keeps the order fair and the talk finite, and asks here only for the next step.
use psys_behavior::{
    advice::{Action, Reason, Turn},
    host::Judges,
};
use psys_outlets::{BoxFuture, Cancel};
use psys_world::{
    life::group::Reaction,
    space::{Floor, Opening},
};
use std::sync::Arc;

/// The judge behind one room.
pub(crate) struct Chair {
    pub space: String,
    pub judges: Arc<dyn Judges>,
}

/// Whoever can answer goes before whoever would only ask back. `None` leaves it to the order in
/// which they waited.
fn weigh(action: Action<'_>, reason: Reason) -> Option<Reaction> {
    let (relevance, warranted) = match (action, reason) {
        (Action::Reply, _) => (1.0, true),
        (Action::Clarify, _) => (0.5, true),
        (_, Reason::Intentional) => (0.0, false),
        _ => return None,
    };
    Some(Reaction {
        relevance,
        warranted,
    })
}

impl Floor for Chair {
    fn reaction<'a>(&'a self, opening: Opening<'a>) -> BoxFuture<'a, Option<Reaction>> {
        Box::pin(async move {
            let visibility = format!("space/{}", self.space);
            let (scope, outlet) = self.judges.snapshot(visibility, opening.sources.to_vec());
            // A member brings no skill and no helper to a room. It only talks.
            let turn = Turn {
                evidence: opening.evidence,
                skill: None,
                delegate: None,
                verified_skills: &[],
                registered_delegates: &[],
                quiet: false,
                min_confidence: self.judges.min_confidence(),
            };
            let cancel = Cancel::default();
            let decided = turn.decide(outlet.as_ref(), scope, &cancel).await.ok()?;
            weigh(decided.action, decided.reason)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_goes_before_a_question_and_doubt_is_no_refusal() {
        let of = |action, reason| weigh(action, reason).map(|one| (one.relevance, one.warranted));
        assert_eq!(of(Action::Reply, Reason::AnswerReady), Some((1.0, true)));
        assert_eq!(
            of(Action::Clarify, Reason::MissingDetail),
            Some((0.5, true))
        );
        assert_eq!(of(Action::Silence, Reason::Intentional), Some((0.0, false)));
        for doubt in [Reason::Abstained, Reason::Unavailable] {
            assert_eq!(of(Action::Silence, doubt), None);
        }
    }
}
