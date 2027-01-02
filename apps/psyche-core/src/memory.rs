// SPDX-License-Identifier: AGPL-3.0-only
//! Person-directed memory. A correction records the original location so that
//! checking its outcome never depends on the old fact remaining visible.
use crate::recall::RecallIndex;
use psys_behavior::habits::Habits;
use psys_cognition::{
    mind::{claim::Layer, deleted::withdraw_deleted},
    moirai::{FactPlace, Remember},
};
use psys_kit::{actions::Actions, seat::CoreSeat};
use psys_outlets::{
    BoxFuture,
    commit::{Commit, Unsure},
    past::Line,
    seat::SourceSeat,
};
use psys_session_journal::{Sessions, tools::Effect};
use psys_types::{At, Call, Json, Owner, SourceRef, Tool};
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, OnceLock};

pub(crate) mod workspace;

pub(crate) const TOOLS: [&str; 2] = ["correct", "remember"];

pub(crate) fn tools() -> [Tool; 2] {
    let quote = json!({"type":"string","description":"Exact unique words from the person's message in this turn, without paraphrasing."});
    let old = json!({"type":"object","additionalProperties":false,
        "description":"Copy record from ids[i][0] and message, start and end from facts[i] of the recalled memory.",
        "properties":{"record":{"type":"integer"},"message":{"type":"string"},
                      "start":{"type":"integer"},"end":{"type":"integer"}},
        "required":["record","message","start","end"]});
    let scope = json!({"type":"string","enum":["personal","project"],
        "description":"personal: the person's own habits, tastes or style, recalled in every folder. project: anything about this folder's code, files or decisions, and when unsure."});
    [
        Tool {
            name: "correct".into(),
            about: "Replace a recalled fact when the person corrects it. Confirm only after saved."
                .into(),
            schema: Json(
                json!({"type":"object","additionalProperties":false,
                "properties":{"old":old,"quote":quote},"required":["old","quote"]})
                .to_string(),
            ),
        },
        Tool {
            name: "remember".into(),
            about: "Save a new fact the person asks you to remember. Confirm only after saved."
                .into(),
            schema: Json(
                json!({"type":"object","additionalProperties":false,
                "properties":{"quote":quote,"scope":scope},"required":["quote","scope"]})
                .to_string(),
            ),
        },
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    record: u64,
    message: String,
    start: usize,
    end: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    quote: String,
    old: Option<Place>,
    /// Absent in a session opened before memories had one.
    scope: Option<Reach>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reach {
    Personal,
    Project,
}

enum Asked {
    Keep(Layer),
    /// Stays in the layer of the fact it corrects.
    Replace(FactPlace),
}

fn parse(call: &Call) -> Result<(String, Asked), &'static str> {
    let Arguments { quote, old, scope } =
        serde_json::from_str(&call.args).map_err(|_| "invalid memory arguments")?;
    match (call.tool.as_str(), old, scope) {
        ("remember", None, Some(Reach::Personal)) => Ok((quote, Asked::Keep(Layer::Personal))),
        ("remember", None, _) => Ok((quote, Asked::Keep(Layer::Workspace))),
        ("correct", Some(p), None)
            if p.record > 0 && !p.message.trim().is_empty() && p.start < p.end =>
        {
            Ok((
                quote,
                Asked::Replace(FactPlace {
                    record: p.record,
                    line: p.message,
                    start: p.start,
                    end: p.end,
                }),
            ))
        }
        _ => Err("invalid memory location"),
    }
}

/// Let memory and its recall index follow the deletion of these lines.
pub(crate) async fn deleted(
    seat: Arc<dyn CoreSeat>,
    past: Sessions,
    owner: &Owner,
    lines: &[SourceRef],
    index: Option<&RecallIndex>,
) -> Result<(), Unsure> {
    // A step that read the text before its deletion can no longer be stored.
    // A line that was withdrawn before is closed already, and the seat refuses it.
    let fallen = seat.fallen(lines).await?;
    for line in lines.iter().filter(|line| !fallen.contains(line)) {
        seat.register_source(line).await?;
    }
    withdraw_deleted(seat.as_ref(), &past, owner).await?;
    match index {
        Some(index) => (index.erase(owner, seat, past).await)
            .map_err(|_| Unsure("the recall index could not follow".into())),
        None => Ok(()),
    }
}

async fn save(
    seat: Arc<dyn SourceSeat>,
    owner: &Owner,
    call: &Call,
    line: &Line,
) -> Result<(), String> {
    let (quote, asked) = parse(call)?;
    seat.register_source(&line.source)
        .await
        .map_err(|_| "engine storage could not confirm the memory source")?;
    let memory = Remember::new(seat);
    let now = At(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "clock unavailable")?
        .as_millis() as u64);
    match asked {
        Asked::Replace(place) => memory.replace(owner, place, line, &quote, now).await,
        Asked::Keep(layer) => {
            let memory = memory.in_layer(layer);
            memory.keep(owner, line, &quote, now).await
        }
    }
    .map(|_| ())
    .map_err(|error| error.0)
}

async fn effect(seat: Arc<dyn Commit>, owner: &Owner, call: &Call, line: &Line) -> Effect {
    let Ok((quote, asked)) = parse(call) else {
        return Effect::Unknown;
    };
    let key = match asked {
        Asked::Replace(place) => Remember::replace_key(&place, line, &quote),
        Asked::Keep(_) => Remember::keep_key(line, &quote),
    };
    let Ok(key) = key else { return Effect::Unknown };
    match Remember::new(seat).done(owner, &key).await {
        Ok(true) => Effect::Happened,
        Ok(false) => Effect::DidNotHappen,
        Err(_) => Effect::Unknown,
    }
}

/// Moirai's side of the durable launch gate.
pub(crate) struct Memory {
    pub seat: Arc<dyn SourceSeat>,
    pub enabled: bool,
    /// Lachesis, once it has started. It may hold a rule from the corrected
    /// words, and the two must not contradict each other.
    pub rules: Arc<OnceLock<Arc<Habits>>>,
}

/// The words of a remembered fact, if it still stands.
async fn told(seat: &dyn SourceSeat, owner: &Owner, place: &FactPlace) -> Option<String> {
    let rows = seat.read("moirai", owner, place.record.saturating_sub(1), 1);
    let rows = rows.await.ok()?;
    let row = rows.first().filter(|row| row.seq == place.record)?;
    let body: serde_json::Value = serde_json::from_str(&row.proposal.body.0).ok()?;
    let fact = body["facts"]
        .as_array()?
        .iter()
        .find(|fact| FactPlace::from_fact(place.record, fact).as_ref() == Some(place))?;
    fact["quote"].as_str().map(str::to_owned)
}

impl Actions for Memory {
    fn owns(&self, tool: &str) -> bool {
        TOOLS.contains(&tool)
    }

    fn refusal(&self) -> Option<&'static str> {
        (!self.enabled).then_some("memory is disabled")
    }

    fn save<'a>(
        &'a self,
        owner: &'a Owner,
        call: &'a Call,
        line: &'a Line,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // Read before the correction takes the old words away.
            let old = match (self.rules.get(), parse(call)) {
                (Some(rules), Ok((_, Asked::Replace(place)))) => {
                    let old = told(self.seat.as_ref(), owner, &place).await;
                    old.map(|old| (rules, place.line, old))
                }
                _ => None,
            };
            save(self.seat.clone(), owner, call, line).await?;
            if let Some((rules, message, old)) = old
                && let Err(cause) = rules.corrected(&message, &old).await
            {
                // The memory is saved. The judge still compares the message
                // with the rules after the turn.
                eprintln!("psyche: a rule from the corrected words may still stand ({cause})");
            }
            Ok(())
        })
    }

    fn effect<'a>(
        &'a self,
        owner: &'a Owner,
        call: &'a Call,
        line: &'a Line,
    ) -> BoxFuture<'a, Effect> {
        Box::pin(effect(self.seat.clone(), owner, call, line))
    }
}

#[cfg(test)]
mod restart;
#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::{
        commit::RecordReader,
        past::{By, What},
    };
    use psys_runtime::SessionSeat;
    use psys_types::{Act, Kind, SourceRef};

    fn scene(correct: bool) -> (Call, Line) {
        let (tool, args, text) = if correct {
            (
                "correct",
                json!({"quote":"Tuesday","old":{"record":1,"message":"one","start":0,"end":6}}),
                "Tuesday",
            )
        } else {
            ("remember", json!({"quote":"Monday"}), "Monday")
        };
        (
            Call {
                act: Act {
                    id: 0,
                    rev: 0,
                    kind: Kind::Outward,
                },
                tool: tool.into(),
                args: args.to_string(),
            },
            Line {
                utc_offset_min: None,
                of: None,
                source: SourceRef {
                    id: if correct { "two" } else { "one" }.into(),
                    revision: 1,
                },
                at: At(1),
                what: What::Said {
                    by: By::Person,
                    text: text.into(),
                },
            },
        )
    }

    #[tokio::test]
    async fn stale_replay_cannot_acknowledge_an_older_revision() {
        let dir = tempfile::tempdir().unwrap();
        let seat = Arc::new(crate::seat::alternate(dir.path().join("seat")));
        seat.start("moirai").await.unwrap();
        let owner = crate::index::owner();
        let (call, line) = scene(false);
        save(seat.clone(), &owner, &call, &line).await.unwrap();

        // A different span advances the same source without reusing the first key.
        let (mut next, mut revised) = scene(false);
        revised.source.revision = 2;
        revised.what = What::Said {
            by: By::Person,
            text: "Now Tuesday".into(),
        };
        next.args = json!({"quote":"Tuesday"}).to_string();
        save(seat.clone(), &owner, &next, &revised).await.unwrap();

        let mut replay = std::pin::pin!(save(seat, &owner, &call, &line));
        // The alternate seat suspends before checking the revision.
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(replay.as_mut().poll(&mut cx).is_pending());
        assert_eq!(
            replay.await,
            Err("engine storage could not confirm the memory source".into())
        );
    }

    #[tokio::test]
    async fn a_line_that_was_forgotten_before_does_not_hold_up_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let seat = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
        let line = |seq, revision| SourceRef {
            id: format!("line/{{}}/{seq}/0"),
            revision,
        };
        seat.withdraw_source(&line(1, 1).id).await.unwrap();
        let past = Sessions::at(dir.path().join("sessions"));
        let owner = crate::index::owner();
        let lines = [line(1, 2), line(2, 2)];
        // Deleting them again works as well.
        for _ in 0..2 {
            deleted(seat.clone(), past.clone(), &owner, &lines, None)
                .await
                .unwrap();
        }
        let fallen = seat.fallen(&lines).await.unwrap();
        assert_eq!(fallen, [line(1, 2)]);
        assert!(seat.register_source(&line(2, 1)).await.is_err());
    }

    #[tokio::test]
    async fn recovery_checks_the_original_location_even_after_withdrawal() {
        let dir = std::env::temp_dir().join(format!(
            "psyche-memory-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let open = || Arc::new(crate::seat::open(dir.join("seat")).unwrap());
        let seat = open();
        seat.start("moirai").await.unwrap();
        let owner = crate::index::owner();
        for correct in [false, true] {
            let (call, line) = scene(correct);
            assert_eq!(
                effect(seat.clone(), &owner, &call, &line).await,
                Effect::DidNotHappen
            );
            save(seat.clone(), &owner, &call, &line).await.unwrap();
            assert_eq!(effect(open(), &owner, &call, &line).await, Effect::Happened);
        }
        assert_eq!(seat.read("moirai", &owner, 0, 10).await.unwrap().len(), 2);
        seat.withdraw_source("one").await.unwrap();
        let (call, line) = scene(true);
        assert_eq!(effect(open(), &owner, &call, &line).await, Effect::Happened);
        std::fs::write(dir.join("seat"), b"{").unwrap();
        assert_eq!(effect(seat, &owner, &call, &line).await, Effect::Unknown);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
