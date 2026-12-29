// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_cognition::moirai::{FactPlace, Recall, Remember};
use psyche_outlets::commit::RecordReader;
use psyche_outlets::{
    At, Cancel, Owner,
    commit::Commit,
    outlets::{HeardIn, OpeningIn, Plugs, SourceRef},
    past::{By, Line, What},
};
use psyche_runtime::{drive::seat::FileSeat, host::dispatch::Dispatcher};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Memory {
    pub id: String,
    pub text: String,
}

fn person(id: &str, text: &str, at: At) -> Line {
    Line {
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        of: None,
        at,
        utc_offset_min: None,
        what: What::Said {
            by: By::Person,
            text: text.into(),
        },
    }
}

async fn store(
    seat: FileSeat,
    owner: &Owner,
    history: &[(&str, &str)],
    correction: Option<(&str, &str)>,
) -> Result<(), String> {
    if let Some((new_id, _)) = correction
        && (!matches!(history.first(), Some(("old", _))) || new_id == "old")
    {
        return Err("a correction needs source old first and a distinct new source".into());
    }
    let seat = Arc::new(seat);
    seat.start("moirai").await.map_err(|e| e.0)?;
    let remember = Remember::new(seat.clone());
    for (i, &(id, text)) in history.iter().enumerate() {
        // Reserve the next tick for a correction, keeping later facts identical across cases.
        let line = person(id, text, At(2 * i as u64 + 1));
        remember
            .keep(owner, &line, text, line.at)
            .await
            .map_err(|e| e.0)?;
        if i == 0
            && let Some((new_id, new_text)) = correction
        {
            let rows = seat.read("moirai", owner, 0, 1).await.map_err(|e| e.0)?;
            let row = rows.first().ok_or("original memory missing")?;
            let body: Value =
                serde_json::from_str(&row.proposal.body.0).map_err(|e| e.to_string())?;
            let old = FactPlace::from_fact(row.seq, &body["facts"][0])
                .ok_or("invalid original memory")?;
            let new = person(new_id, new_text, At(line.at.0 + 1));
            remember
                .replace(owner, old, &new, new_text, new.at)
                .await
                .map_err(|e| e.0)?;
        }
    }
    Ok(())
}

pub async fn recall(
    history: &[(&str, &str)],
    correction: Option<(&str, &str)>,
    question: &str,
    targeted: bool,
) -> Result<Vec<Memory>, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = dir.path().join("seat");
    let owner = Owner::new("memory-eval", "person", "agent").ok_or("invalid owner")?;
    store(
        FileSeat::open(&path).map_err(|e| e.0)?,
        &owner,
        history,
        correction,
    )
    .await?;

    // Reopen with a fresh session so neither outlet can suppress the other's hits.
    let recall = Recall::new(Arc::new(FileSeat::open(&path).map_err(|e| e.0)?));
    let mut plugs = Plugs::default();
    plugs.opening.push(Box::new(recall.clone()));
    plugs.heard.push(Box::new(recall));
    psyche_cognition::moirai::require(&mut plugs);
    let dispatcher = Dispatcher::new(plugs).map_err(|e| e.to_string())?;
    let cancel = Cancel::default();
    let session = "evaluation".into();
    let report = if targeted {
        dispatcher
            .heard(
                HeardIn {
                    owner,
                    session,
                    words: question.into(),
                },
                &cancel,
            )
            .await
    } else {
        dispatcher
            .opening(OpeningIn { owner, session }, &cancel)
            .await
    };
    if let Some(failure) = report.failures.first() {
        return Err(format!("{} failed: {:?}", failure.plug, failure.reason));
    }

    let mut memories = Vec::new();
    for (_, note) in report.value {
        let body: Value = serde_json::from_str(&note.text).map_err(|e| e.to_string())?;
        for fact in body["facts"].as_array().ok_or("missing recall facts")? {
            let id = fact["message"].as_str().ok_or("missing recall source")?;
            let text = fact["text"].as_str().ok_or("missing recall text")?;
            if !note.from.iter().any(|source| source.id == id) {
                return Err("recall source missing from note".into());
            }
            memories.push(Memory {
                id: id.into(),
                text: text.into(),
            });
        }
    }
    Ok(memories)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn correction_replaces_the_old_words_and_their_source() {
        let history = [("old", "기차는 월요일에 출발해요.")];
        let correction = Some(("change", "기차는 화요일에 출발해요."));
        assert_eq!(
            recall(&history, None, "월요일", true).await.unwrap(),
            [Memory {
                id: "old".into(),
                text: "기차는 월요일에 출발해요.".into(),
            }]
        );
        for targeted in [false, true] {
            let found = recall(&history, correction, "기차가 언제 출발해요?", targeted)
                .await
                .unwrap();
            assert_eq!(
                found,
                [Memory {
                    id: "change".into(),
                    text: "기차는 화요일에 출발해요.".into(),
                }]
            );
        }
        assert!(
            recall(&history, correction, "월요일", true)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_question_recovers_the_correction_beyond_six_standing_facts() {
        let history = [
            ("old", "The ferry leaves Monday."),
            ("fruit", "I like pears."),
            ("sport", "I play tennis."),
            ("pet", "My cat is grey."),
            ("music", "I play piano."),
            ("garden", "I grow roses."),
            ("home", "I live in Oslo."),
        ];
        let correction = Some(("update", "The ferry leaves Tuesday."));
        let question = "When does the ferry leave?";
        let opening = recall(&history, correction, question, false).await.unwrap();
        assert_eq!(
            opening.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["home", "garden", "music", "pet", "sport", "fruit"]
        );
        assert_eq!(
            recall(&history, correction, question, true).await.unwrap(),
            [Memory {
                id: "update".into(),
                text: "The ferry leaves Tuesday.".into(),
            }]
        );
        let other = recall(&history[1..], None, "What do I play?", true)
            .await
            .unwrap();
        assert_eq!(
            other.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["music", "sport"]
        );
    }

    #[tokio::test]
    async fn a_correction_requires_distinct_original_and_new_sources() {
        let correction = Some(("change", "Take the tram."));
        assert!(recall(&[], correction, "tram", true).await.is_err());
        assert!(
            recall(&[("other", "Take the bus.")], correction, "tram", true)
                .await
                .is_err()
        );
        let history = [("old", "Take the bus.")];
        assert!(
            recall(&history, Some(("old", "Take the tram.")), "tram", true)
                .await
                .is_err()
        );
    }
}
