// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_outlets::past::{By, Past, What};

fn row(id: &str, speaker: Option<&str>, person: bool) -> Value {
    json!({"id":id,"session":"s","speaker":speaker,"person":person,
        "at":"2025-01-01T00:00:00Z","text":"Please always use metric units."})
}

#[tokio::test]
async fn replay_preserves_roles_without_changing_space_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "same")?;
    let owner = ledger.owner()?;
    let mut unmarked = row("a", Some("Mira"), false);
    unmarked.as_object_mut().unwrap().remove("person");
    ledger.stage(unmarked.to_string().as_bytes())?;
    let input = format!(
        "{}\n{}",
        row("a", Some("Mira"), false),
        row("b", Some("Mira"), true)
    );
    assert_eq!(ledger.stage(input.as_bytes())?, 1);
    drop(ledger);
    let mut ledger = Ledger::open(dir.path(), "same")?;
    assert_eq!(ledger.owner()?, owner);
    assert_eq!(ledger.stage(input.as_bytes())?, 0);
    let rows = ledger.lines()?;
    assert!(!rows[0].0.person);
    assert!(rows[1].0.person);
    let seat = seat::Seat::new(ledger)?;
    let id = seat.ended(&owner).await.unwrap().remove(0).0;
    let lines = seat.stretch(&owner, &id).await.unwrap().unwrap().lines;
    assert_eq!(lines.len(), 2);
    for (line, expected) in lines.iter().zip([By::Other("Mira".into()), By::Person]) {
        let What::Said { by, .. } = &line.what else {
            panic!("missing original words");
        };
        assert_eq!(by, &expected);
    }
    Ok(())
}

#[test]
fn a_person_needs_a_speaker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "x")?;
    let err = ledger
        .stage(row("a", None, true).to_string().as_bytes())
        .unwrap_err();
    assert!(err.to_string().contains("speaker"));
    Ok(())
}

#[test]
fn conflicting_labels_roll_back_the_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "x")?;
    ledger.stage(row("a", Some("Mira"), true).to_string().as_bytes())?;
    drop(ledger);
    let mut ledger = Ledger::open(dir.path(), "x")?;
    let input = format!(
        "{}\n{}",
        row("b", Some("Mira"), true),
        row("c", Some("Tim"), true)
    );
    let err = ledger.stage(input.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("conflicting owner"));
    assert_eq!(ledger.lines()?.len(), 1);
    Ok(())
}

#[test]
fn a_stored_marker_cannot_change_in_either_direction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "x")?;
    for (id, first) in [("a", false), ("b", true)] {
        let input = |person| row(id, Some("Mira"), person).to_string();
        ledger.stage(input(first).as_bytes())?;
        let err = ledger.stage(input(!first).as_bytes()).unwrap_err();
        assert!(err.to_string().contains("person marker"));
    }
    Ok(())
}
