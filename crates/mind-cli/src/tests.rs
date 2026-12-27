// SPDX-License-Identifier: MIT
use super::*;
use crate::ledger::reference;
use psyche_cognition::mind::claim::{Claim, Kind, Moment, Quote, Span, Standing, Verdict};
use psyche_outlets::{
    At, Json,
    commit::{Claimed, Commit, Committed, Step, StepKey},
    run::{Asked, Todo, Worker},
};
use std::sync::Arc;

mod person;

const INPUT: &[u8] =
    br#"{"session":"s","id":"a","speaker":"Mira","at":"1960-01-01T00:00:00Z","text":"Oslo"}
{"session":"s","id":"b","speaker":"Tim","at":"2020-01-01T00:00:00Z","text":"Rome"}"#;

#[test]
fn search_and_answer_allow_only_positive_recall_overrides() -> Result<()> {
    for name in ["search", "answer"] {
        let args = ["psyche-mind", name, "--space", "x", "--question", "where?"];
        let parse = |extra: &[&str]| {
            Command::try_parse_from(args.into_iter().chain(extra.iter().copied())).map(|command| {
                match command {
                    Command::Search(q) | Command::Answer(q) => q.recall_ms,
                    _ => unreachable!(),
                }
            })
        };
        assert_eq!(parse(&[])?, None);
        assert_eq!(parse(&["--recall-ms", "30000"])?, Some(30000));
        assert!(parse(&["--recall-ms", "0"]).is_err());
    }
    Ok(())
}

#[test]
fn ledger_syncs_the_wal_at_every_commit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ledger = Ledger::open(dir.path(), "durable")?;
    let mode: String = ledger
        .db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    let sync: i64 = ledger
        .db
        .query_row("PRAGMA synchronous", [], |r| r.get(0))?;
    assert_eq!(mode, "wal");
    assert_eq!(sync, 2); // FULL
    Ok(())
}

#[test]
fn conflicting_replay_rolls_back_new_lines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "x")?;
    ledger.stage(INPUT)?;
    let conflict = String::from_utf8(INPUT.to_vec())?
        .replace("\"a\"", "\"new\"")
        .replace("Rome", "Paris");
    assert!(ledger.stage(conflict.as_bytes()).is_err());
    assert_eq!(ledger.lines()?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn restarting_skips_completed_empty_steps_and_preserves_pending_lines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "../x")?;
    let input =
        String::from_utf8(INPUT.to_vec())?.replace("\"s\",\"id\":\"b\"", "\"t\",\"id\":\"b\"");
    ledger.stage(input.as_bytes())?;
    let seat = Arc::new(seat::Seat::new(ledger)?);
    let engine = psyche_cognition::mind::engine::Engine::new(
        seat.clone(),
        seat.clone(),
        Arc::new(psyche_cognition::mind::recall::MemoryView::default()),
        "local".into(),
    );
    let Some(Todo::Ask(step, runs)) = engine.next(&seat.owner, At(0)).await.unwrap() else {
        panic!("missing form")
    };
    let Claimed::Yours(claim) = seat.claim(step.clone(), At(0), 1, 2).await.unwrap() else {
        panic!("not claimed")
    };
    let records = engine
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &Json(r#"{"claims":[]}"#.into()),
            }],
        )
        .unwrap();
    assert_eq!(
        seat.commit(claim, records).await.unwrap(),
        Committed::Written(vec![2])
    );
    drop(engine);
    drop(seat);
    let mut again = Ledger::open(dir.path(), "../x")?;
    assert_eq!(again.stage(input.as_bytes())?, 0);
    assert_eq!(again.stats()?["pending"], 1);
    assert_eq!(again.mark()?.record, 2);
    assert!(Ledger::open(dir.path(), "../X")?.lines()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn stale_claim_cannot_write_after_reclaim_or_stop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let seat = seat::Seat::new(Ledger::open(dir.path(), "seat")?)?;
    let step = Step {
        engine: psyche_cognition::mind::engine::NAME.into(),
        owner: seat.owner.clone(),
        key: StepKey("turn/1/period/9".into()),
        basis: vec![],
        seen: Some(0),
    };
    let claim = |now| seat.claim(step.clone(), At(now), 5, 10);
    let Claimed::Yours(old) = claim(1).await.unwrap() else {
        panic!()
    };
    assert_eq!(claim(2).await.unwrap(), Claimed::Held(At(6)));
    let Claimed::Yours(second) = claim(6).await.unwrap() else {
        panic!()
    };
    assert!(matches!(
        seat.commit(old, vec![]).await.unwrap(),
        Committed::Refused(_)
    ));
    seat.stop(&step.engine).await.unwrap();
    assert!(matches!(
        seat.commit(second, vec![]).await.unwrap(),
        Committed::Refused(_)
    ));
    seat.start(&step.engine).await.unwrap();
    let Claimed::Yours(last) = claim(7).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        seat.commit(last, vec![]).await.unwrap(),
        Committed::Written(vec![])
    );
    assert_eq!(claim(8).await.unwrap(), Claimed::Already);
    assert_eq!(
        seat.done(&step.engine, &seat.owner, 0, 1).await.unwrap(),
        vec![(1, step.key)]
    );
    Ok(())
}

fn store(ledger: &mut Ledger, claims: &[Claim], verdicts: &[Verdict]) -> Result<()> {
    let tx = ledger.db.transaction()?;
    ledger::write(&tx, claims, verdicts)?;
    tx.commit()?;
    Ok(())
}

#[test]
fn withdrawal_removes_dependents_and_preserves_independent_evidence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "x")?;
    ledger.stage(INPUT)?;
    let lines = ledger
        .lines()?
        .into_iter()
        .map(|(l, _)| l)
        .collect::<Vec<_>>();
    let mut first = Claim {
        kind: Kind::Fact,
        holder: "Mira".into(),
        origin: None,
        text: "Oslo".into(),
        relation: None,
        about: vec![],
        held: Span::default(),
        said_at: None,
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at: Moment(0),
        fiction: true,
        always: false,
        evidence: vec![Quote {
            line: lines[0].source.clone(),
            start: 0,
            end: 4,
        }],
        derived_from: vec![],
        replaces: None,
    };
    let mut other = first.clone();
    other.evidence.push(Quote {
        line: lines[1].source.clone(),
        start: 0,
        end: 4,
    });
    store(&mut ledger, std::slice::from_ref(&first), &[])?;
    first.evidence.clear();
    first.derived_from.push(reference("record:2".into()));
    first.fiction = false;
    let mut invalid = other.clone();
    invalid.evidence.clear();
    assert!(store(&mut ledger, &[first.clone(), invalid], &[]).is_err());
    assert_eq!(ledger.claims()?.len(), 1);
    store(
        &mut ledger,
        &[
            first,
            Claim {
                text: "Rome".into(),
                evidence: other.evidence[1..].to_vec(),
                ..other
            },
        ],
        &[],
    )?;
    assert!(ledger.claims()?[1].1.fiction);
    let verdict = Verdict {
        earlier: reference("record:2".into()),
        later: reference("record:4".into()),
        standing: Standing::Undecided,
        boundary: None,
        learned_at: Moment(10),
    };
    store(&mut ledger, &[], &[verdict])?;
    let page = Claim {
        kind: Kind::Page,
        fiction: false,
        derived_from: vec![reference("record:5".into())],
        ..ledger.claims()?.remove(1).1
    };
    store(&mut ledger, &[page], &[])?;
    assert!(ledger.claims()?[3].1.fiction);
    assert_eq!(ledger.forget("a")?, 5);
    assert!(ledger.verdicts()?.is_empty());
    assert_eq!(ledger.stage(INPUT)?, 0);
    let remaining = ledger.claims()?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].0, 4);
    assert_eq!(ledger.lines()?[0].0.source.id, "b");
    Ok(())
}
