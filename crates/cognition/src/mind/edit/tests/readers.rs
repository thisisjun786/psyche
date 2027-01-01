// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    period::timeline,
    thought::{Material, Thought},
};
use psys_outlets::commit::RecordReader;
use psys_outlets::outlets::{Cx, OpeningIn};

#[test]
fn timeline_follows_the_correction_only_after_it_is_known() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let rows = f.list().claims;
    let (_, view) = f.follow();
    let verdicts: Vec<_> = block(view.verdicts(&owner(), &[1, 2]))
        .unwrap()
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    let home = |at| {
        timeline(&rows, &verdicts, "Ada", "home", at)
            .into_iter()
            .map(|r| r.seq)
            .collect::<Vec<_>>()
    };
    assert_eq!(home(Some(Moment(29))), [1]);
    assert_eq!(home(None), [2]);
}

#[test]
fn versions_connect_in_both_directions() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let (_, view) = f.follow();
    for seq in [1, 2] {
        let rows = block(view.versions(&owner(), seq)).unwrap();
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2]);
    }
}

#[test]
fn opening_shows_the_correction_without_the_obsolete_words() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let (engine, _) = f.follow();
    let notes = block(engine.opening(
        &OpeningIn {
            owner: owner(),
            session: "later".into(),
        },
        &Cx {
            now: At(100),
            utc_offset_min: None,
            deadline: At(3100),
            cancel: Cancel::default(),
        },
        32000,
    ))
    .unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("서울"));
    assert!(!notes[0].text.contains("Oslo"));
}

#[test]
fn a_reopened_session_excludes_only_the_retained_correction() {
    let _clock = crate::mind::clock::freeze();
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let input = OpeningIn {
        owner: owner(),
        session: "later".into(),
    };
    let cx = Cx {
        now: At(100),
        utc_offset_min: None,
        deadline: At(3100),
        cancel: Cancel::default(),
    };
    let open = |engine: &Engine| block(engine.opening(&input, &cx, 16000)).unwrap();
    let notes = open(&f.follow().0);
    assert_eq!(notes.len(), 1);
    let (engine, _) = f.follow();
    engine.restore(&input.owner, &input.session, &notes);
    assert!(open(&engine).is_empty());
    let ranges = &f.list().claims[1].claim.evidence;
    engine.restore_with_ranges(&input.owner, &input.session, &[], ranges);
    assert!(open(&engine).is_empty());
    engine.restore(&input.owner, &input.session, &[]);
    assert_eq!(open(&engine)[0].text, notes[0].text);
}

#[test]
fn period_does_not_reopen_a_direct_correction() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let (_, view) = f.follow();
    let material = Material {
        fresh: f.list().claims,
        verdicts: block(view.verdicts(&owner(), &[1, 2])).unwrap(),
        ..Material::default()
    };
    assert!(Period.ask(&material, Moment(40)).is_empty());
    assert!(Period.settled(&material, Moment(40)).verdicts.is_empty());
}

#[test]
fn a_preexisting_dispute_survives_an_independent_correction() {
    let f = setup(Kind::Fact);
    let mut peer = f.list().claims.remove(0).claim;
    peer.text = "Rome".into();
    peer.evidence[0].line = Ref::from(&source("peer"));
    peer.relation = None;
    write(
        &*f.seat,
        "peer",
        vec![Proposal {
            kind: kind::CLAIM.into(),
            body: Json(serde_json::to_string(&peer).unwrap()),
            made_from: peer.rests_on(),
            at: At(3),
        }],
    );
    let v = Verdict {
        earlier: Ref::from(&record(1)),
        later: Ref::from(&record(2)),
        standing: Standing::Undecided,
        boundary: None,
        learned_at: Moment(4),
    };
    write(
        &*f.seat,
        "dispute",
        vec![Proposal {
            kind: kind::VERDICT.into(),
            body: Json(serde_json::to_string(&v).unwrap()),
            made_from: v.rests_on(),
            at: At(4),
        }],
    );
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 3))),
        Ok(4)
    );
    let rows = f.list().claims;
    assert_eq!(rows[0].undecided, [2]);
    assert!(rows[2].undecided.is_empty());
    f.seat.withdraw("second").unwrap();
    assert_eq!(f.list().claims[0].undecided, [2]);
    assert_eq!(rows[0].replaced_by, Some(4));
}

#[test]
fn existing_replacement_verdict_blocks_the_edit() {
    let f = setup(Kind::Fact);
    let mut peer = f.list().claims.remove(0).claim;
    peer.text = "Rome".into();
    peer.evidence[0].line = Ref::from(&source("peer"));
    peer.relation = None;
    write(
        &*f.seat,
        "peer",
        vec![Proposal {
            kind: kind::CLAIM.into(),
            body: Json(serde_json::to_string(&peer).unwrap()),
            made_from: peer.rests_on(),
            at: At(3),
        }],
    );
    let v = Verdict {
        earlier: Ref::from(&record(1)),
        later: Ref::from(&record(2)),
        standing: Standing::Replaces(Why::Changed),
        boundary: Some(Moment(3)),
        learned_at: Moment(4),
    };
    write(
        &*f.seat,
        "change",
        vec![Proposal {
            kind: kind::VERDICT.into(),
            body: Json(serde_json::to_string(&v).unwrap()),
            made_from: v.rests_on(),
            at: At(4),
        }],
    );
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 3))),
        Err(Error::Replaced)
    );
    assert_eq!(f.receipts().len(), 3);
}

#[test]
fn pagination_advances_past_non_claims_in_a_large_batch() {
    let f = setup(Kind::Fact);
    let mut rows = vec![
        Proposal {
            kind: kind::LEFT_OUT.into(),
            body: Json("{}".into()),
            made_from: vec![],
            at: At(2),
        };
        256
    ];
    rows.push(
        block(f.seat.read(NAME, &owner(), 0, 1))
            .unwrap()
            .remove(0)
            .proposal,
    );
    write(&*f.seat, "large", rows);
    let (_, view) = f.follow();
    let page = |after| block(f.edits.list(&owner(), &*view, after)).unwrap();
    let first = page(0);
    assert_eq!(first.through, 258);
    assert_eq!(first.claims.len(), 1);
    let middle = page(first.after);
    assert!(middle.claims.is_empty());
    let last = page(middle.after);
    assert_eq!(last.claims[0].seq, 258);
    assert_eq!(last.after, last.through);
}

#[test]
fn listing_rejects_lag_in_either_stream_but_accepts_empty_receipts() {
    let f = setup(Kind::Fact);
    let (engine, view) = f.follow();
    let list = || block(f.edits.list(&owner(), &*view, 0));
    write(&*f.seat, "empty", vec![]);
    assert_eq!(list().unwrap().through, 2);
    block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 2))).unwrap();
    assert!(matches!(list(), Err(Error::Behind)));
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    assert_eq!(
        block(f.edits.list(&owner(), &*view, 1)).unwrap().claims[0].seq,
        3
    );
    f.seat.withdraw("second").unwrap();
    assert!(matches!(list(), Err(Error::Behind)));
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    assert_eq!(list().unwrap().claims.len(), 1);
}
