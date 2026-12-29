// SPDX-License-Identifier: AGPL-3.0-only
//! The form wire format accepts one quote per item. Build the joint proposal
//! here, where the engine's private writer is available, for both real seats.
#[cfg(test)]
use crate::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Span},
    engine::ledger::claim_record,
};

pub const JOINT: &str = "amberquill";
pub const CONTROL: &str = "silverfern";
pub const LINES: [(&str, &str); 3] = [
    ("first", "The first half is amber."),
    ("second", "The last half is quill."),
    ("other", "The garden is open."),
];

#[test]
fn joint_proposals() {
    let mut rows = vec![];
    for (text, lines) in [(JOINT, &LINES[..2]), (CONTROL, &LINES[2..])] {
        let claim = Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: "Ada".into(),
            origin: None,
            text: text.into(),
            relation: None,
            about: vec![text.into()],
            held: Span::default(),
            said_at: Some(Moment(5)),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(5),
            fiction: false,
            always: false,
            evidence: lines
                .iter()
                .map(|&(id, words)| Quote {
                    line: Ref {
                        id: id.into(),
                        revision: 1,
                    },
                    start: 0,
                    end: words.len() as u32,
                })
                .collect(),
            derived_from: vec![],
            replaces: None,
        };
        let p = claim_record(&claim);
        assert_eq!(serde_json::from_str::<Claim>(&p.body.0).unwrap(), claim);
        let sources: Vec<_> = p.made_from.iter().map(Ref::from).collect();
        rows.push((p.kind, p.at.0, p.body.0, sources));
    }
    if let Some(path) = std::env::var_os("PSYCHE_JOINT_PROPOSALS") {
        std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    }
}
