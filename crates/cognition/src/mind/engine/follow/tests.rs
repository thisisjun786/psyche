// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::{Standing, Verdict};
use psyche_outlets::{
    Json,
    commit::{Proposal, StepKey},
};

fn row(seq: u64, kind: &str, body: &str) -> Record {
    Record {
        seq,
        engine: NAME.into(),
        owner: Owner::new("product", "person", "agent").unwrap(),
        key: StepKey("think/1/period/key".into()),
        proposal: Proposal {
            kind: kind.into(),
            body: Json(body.into()),
            at: At(12),
            made_from: vec![],
        },
    }
}

#[test]
fn verdicts_keep_their_own_number_and_omissions_advance_only_the_record_mark() {
    let verdict = Verdict {
        earlier: Ref::from(&record(1)),
        later: Ref::from(&record(3)),
        standing: Standing::Undecided,
        boundary: None,
        learned_at: Moment(12),
    };
    let decision = row(
        7,
        super::super::kind::VERDICT,
        &serde_json::to_string(&verdict).unwrap(),
    );
    let owner = decision.owner.clone();
    let mut batch = Batch {
        upto: Mark {
            record: 3,
            withdrawal: 12,
        },
        ..Batch::default()
    };
    append(&mut batch, &owner, decision).unwrap();
    append(
        &mut batch,
        &owner,
        row(10, super::super::kind::LEFT_OUT, "{}"),
    )
    .unwrap();
    assert_eq!(batch.verdicts, [(7, verdict)]);
    assert!(batch.claims.is_empty());
    assert_eq!(
        batch.upto,
        Mark {
            record: 10,
            withdrawal: 12
        }
    );
}

#[test]
fn unreadable_claim_does_not_advance_the_cursor_past_it() {
    let invalid = row(2, super::super::kind::CLAIM, "{}");
    let mut batch = Batch::default();
    let owner = invalid.owner.clone();
    assert!(append(&mut batch, &owner, invalid).is_err());
    assert_eq!(batch.upto.record, 0);
}

#[test]
fn a_foreign_record_cannot_move_this_owners_mark() {
    let owner = Owner::new("product", "person", "other-agent").unwrap();
    let mut batch = Batch::default();
    assert!(append(&mut batch, &owner, row(9, super::super::kind::DOUBT, "{}")).is_err());
    assert_eq!(batch.upto.record, 0);
}
