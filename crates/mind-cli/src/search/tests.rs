// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_cognition::mind::{
    claim::{Claim, Kind, Span},
    engine::{NAME, kind},
    ports::Batch,
    recall::MemoryView,
};
use psyche_outlets::{
    Json,
    commit::{Claimed, Commit, Committed, Proposal, Step, StepKey},
    outlets::{Seen, SourceRef},
};

const ALWAYS: [&str; 2] = ["Use metric units.", "Keep replies short."];

#[test]
fn only_fitting_opening_notes_suppress_heard_ranges() -> Result<()> {
    let note = Note {
        text: json!({"memory_data":[{"text":"Oslo"}],"moirai_ranges":[[0,0,4]]}).to_string(),
        from: vec![SourceRef {
            id: "a".into(),
            revision: 1,
        }],
        seen: Seen::ModelOnly,
    };
    let limit = tiktoken_rs::o200k_base_singleton().count_ordinary(&note.text) * 4;
    let (notes, text, given) = retain(vec![note.clone()], limit)?;
    assert_eq!(text, note.text);
    assert_eq!(
        given,
        vec![Quote {
            line: (&note.from[0]).into(),
            start: 0,
            end: 4
        }]
    );
    let (notes, text, given) = retain(notes, limit - 1)?;
    assert!(notes.is_empty() && text.is_empty() && given.is_empty());
    Ok(())
}

async fn fixture(
    readings: usize,
    always: &[&str],
    lines: usize,
    until: Option<Moment>,
) -> Result<(tempfile::TempDir, Arc<Seat>, Arc<dyn View>)> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "notes")?;
    let mut input = String::new();
    let mut add = |id: String, text: &str| {
        let row =
            json!({"session":id,"id":id,"speaker":"Mira","at":"2025-01-01T00:00:00Z","text":text});
        input.push_str(&row.to_string());
        input.push('\n');
    };
    for i in 0..readings {
        add(
            format!("r{i}"),
            &format!("{} {i}", "봄날의 산책 ".repeat(12)),
        );
    }
    for (i, text) in always.iter().enumerate() {
        add(format!("a{i}"), text);
    }
    for i in 0..lines {
        add(
            format!("l{i}"),
            &format!("harbor {i}{}", " blue sea".repeat(200)),
        );
    }
    ledger.stage(input.as_bytes())?;
    let owner = ledger.owner()?;
    let batch = Batch {
        upto: ledger.mark()?,
        said: ledger
            .lines()?
            .into_iter()
            .map(|(line, _)| (line, vec![]))
            .collect(),
        ..Batch::default()
    };
    let view = Arc::new(MemoryView::default());
    view.apply(&owner, &batch).await.unwrap();
    let seat = Arc::new(Seat::new(ledger)?);
    if readings + always.len() > 0 {
        let mut proposals = Vec::new();
        for (i, (line, _)) in batch.said.iter().take(readings + always.len()).enumerate() {
            let standing = i >= readings;
            let claim = Claim {
                confidence: None,
                visibility: Default::default(),
                layer: Default::default(),
                revision_state: None,
                kind: if standing { Kind::Fact } else { Kind::Reading },
                holder: owner.agent().into(),
                origin: None,
                text: line.text.clone(),
                relation: None,
                about: vec![owner.person().into()],
                held: Span {
                    from: None,
                    to: until,
                },
                said_at: None,
                utc_offset_min: None,
                held_utc_offset_min: None,
                learned_at: line.at,
                fiction: false,
                always: standing,
                evidence: vec![Quote {
                    line: line.source.clone(),
                    start: 0,
                    end: line.text.len().try_into()?,
                }],
                derived_from: vec![],
                replaces: None,
            };
            proposals.push(Proposal {
                kind: kind::CLAIM.into(),
                at: At(1),
                body: Json(serde_json::to_string(&claim)?),
                made_from: claim.rests_on(),
            });
        }
        let step = Step {
            engine: NAME.into(),
            owner,
            key: StepKey("think/1/reading/1".into()),
            basis: proposals.iter().flat_map(|p| p.made_from.clone()).collect(),
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step, At(1), 1000, 1).await.unwrap() else {
            panic!("missing claim")
        };
        assert!(matches!(
            seat.commit(claim, proposals).await.unwrap(),
            Committed::Written(_)
        ));
    }
    Ok((dir, seat, view))
}

async fn search(seat: &Arc<Seat>, view: &Arc<dyn View>, limit: usize) -> Result<Value> {
    let mut query = recall::Query::new(&seat.owner, "harbor", Moment(1));
    query.seat = Some(seat.as_ref());
    let out = memories(seat, view.clone(), query, limit).await?;
    let encoder = tiktoken_rs::o200k_base_singleton();
    let opening = out["opening"].as_str().unwrap();
    let heard = out["heard"].as_str().unwrap();
    let text = [opening, heard]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(out["text"], text);
    assert_eq!(out["memory_tokens"], encoder.count_ordinary(&text));
    assert!(encoder.count_ordinary(opening) <= limit / 4);
    assert!(encoder.count_ordinary(&text) <= limit);
    Ok(out)
}

#[tokio::test]
async fn oversized_opening_keeps_standing_requests_before_readings() -> Result<()> {
    let (_dir, seat, view) = fixture(10, &ALWAYS, 5, None).await?;
    let out = search(&seat, &view, 1024).await?;
    let note: Value = serde_json::from_str(out["opening"].as_str().unwrap())?;
    let entries = note["memory_data"].as_array().unwrap();
    assert_eq!(entries[0]["text"], ALWAYS[0]);
    assert_eq!(entries[1]["text"], ALWAYS[1]);
    assert!(entries.len() < 12);
    assert_eq!(
        entries.len(),
        note["moirai_ranges"].as_array().unwrap().len()
    );
    assert!(out["heard"].as_str().unwrap().contains("harbor"));
    Ok(())
}

#[tokio::test]
async fn fitting_opening_is_byte_identical() -> Result<()> {
    let (_dir, seat, view) = fixture(0, &ALWAYS, 2, None).await?;
    let engine = seat.engine(view.clone(), String::new());
    let input = OpeningIn {
        owner: seat.owner.clone(),
        session: "cli".into(),
    };
    let cx = Cx {
        utc_offset_min: None,
        now: At(1),
        deadline: At(3001),
        cancel: Default::default(),
    };
    let full = psyche_outlets::outlets::Plug::<Opening>::at(&engine, &input, &cx)
        .await
        .unwrap();
    assert_eq!(full.len(), 1);
    let out = search(&seat, &view, 1024).await?;
    assert_eq!(out["opening"], full[0].text);
    // Both matches fit only if recall borrows the unused opening allowance.
    let heard: Value = serde_json::from_str(out["heard"].as_str().unwrap())?;
    assert_eq!(heard["memory_data"].as_array().unwrap().len(), 2);
    assert!(out["heard_tokens"].as_u64().unwrap() > 768);
    Ok(())
}

#[tokio::test]
async fn empty_opening_leaves_the_entire_budget_for_matches() -> Result<()> {
    let (_dir, seat, view) = fixture(0, &[], 100, None).await?;
    for limit in [4096, 12_288, 32_768] {
        let out = search(&seat, &view, limit).await?;
        assert_eq!(out["opening"], "");
        assert_eq!(out["heard"], out["text"]);
        let spent = usize::try_from(out["heard_tokens"].as_u64().unwrap())?;
        // A complete matching row, including JSON framing, costs about 420 tokens.
        assert!(limit - spent < 450, "{spent} of {limit} tokens");
    }
    Ok(())
}

#[tokio::test]
async fn pre_epoch_opening_uses_the_recall_instant() -> Result<()> {
    let (_dir, seat, view) = fixture(0, &ALWAYS, 0, Some(Moment(0))).await?;
    for (at, expected) in [(-1, true), (0, false)] {
        let query = recall::Query::new(&seat.owner, "metric", Moment(at));
        let out = memories(&seat, view.clone(), query, 4096).await?;
        assert_eq!(
            out["opening"].as_str().unwrap().contains(ALWAYS[0]),
            expected
        );
    }
    Ok(())
}
