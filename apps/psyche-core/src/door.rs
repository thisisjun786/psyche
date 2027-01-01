// SPDX-License-Identifier: AGPL-3.0-only
//! The work envelope of an open conversation. Themis brings the page of a door,
//! Daedalus the envelope, and this joins them: a note in the journal names the
//! door, so the same envelope is there after a restart. Each child gets its own
//! piece, and a request for more than there is starts nothing.
use crate::goals::{Goals, Running};
use psys_behavior::voice::Rules;
use psys_harness::{Ask, Criterion, Envelope, Page, Reach, Route, Slice, Wider};
use psys_kit::hands::{PlanMode, classify};
use psys_runtime::{WorkerMode, WorkerSpec};
use psys_types::{Door, Entry, Item, Kind};

/// A goal is quoted in every piece, so a pasted log must not fill them all.
const MAX_GOAL: usize = 4_000;

/// The journal's name for the envelope of a door.
pub(crate) fn note_name(door: Door) -> &'static str {
    match door {
        Door::Dw => "door-dw",
        Door::Du => "door-du",
        Door::Dg => "door-dg",
        Door::Dc => "door-dc",
    }
}

/// What the host notes of a conversation add up to. No text of a model or a
/// person can change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Standing {
    pub reach: Reach,
    /// The door that is open and where in the journal it opened.
    door: Option<(Door, usize)>,
}

pub(crate) fn standing(items: &[Item]) -> Standing {
    let mut now = Standing {
        reach: Reach::Act,
        door: None,
    };
    for (at, item) in items.iter().enumerate() {
        let Entry::Note(name, _) = &item.event else {
            continue;
        };
        match name.as_str() {
            "mode-plan" => now.reach = Reach::Look,
            "mode-default" => {
                now.reach = Reach::Act;
                // Whoever lifts the limit of a door has left it.
                now.door = now.door.filter(|(door, _)| Reach::of(*door) == Reach::Act);
            }
            name => {
                let opened = Door::ALL.into_iter().find(|door| note_name(*door) == name);
                if let Some(door) = opened {
                    now.door = Some((door, at));
                    // A project's page for `dg` does not end plan mode. The note
                    // of a changed mode says so, never this one.
                    if Reach::of(door) != Reach::Act {
                        now.reach = Reach::of(door);
                    }
                }
            }
        }
    }
    now
}

/// What every piece of work through this door shows, and when it stops early.
pub(crate) fn terms(door: Door) -> (&'static str, &'static [&'static str]) {
    match door {
        Door::Dw => (
            "Each claim names the file and line, the command or the link it rests on",
            &["the answer would need a change to files or settings"],
        ),
        Door::Du => (
            "Each done check names a result that someone can see",
            &["what is left is for the person to choose"],
        ),
        Door::Dg => (
            "The narrowest check that covers each change ran, and the report says what it showed",
            &[
                "the next step is hard to undo or changes what the person asked for",
                "two fixes built on the same idea failed",
            ],
        ),
        Door::Dc => (
            "Each finding names the run or the line that proves it",
            &["the check would change the original or send something out"],
        ),
    }
}

fn whole(door: Door, reach: Reach, goal: &str) -> Envelope {
    let mut envelope = Envelope::new(Route::door(door, None), goal);
    envelope.reach = envelope.reach.min(reach);
    let (shows, stops) = terms(door);
    envelope.criteria = vec![Criterion::read(shows)];
    envelope.stop = stops.iter().map(ToString::to_string).collect();
    envelope
}

/// What the model is told when a door opens.
pub(crate) fn note(door: Door, reach: Reach) -> String {
    let envelope = whole(door, reach, "");
    let mut text = format!(
        "Work envelope of {}: {}\nDone when: {}.\nStop when: {}.\nA child you delegate to gets this \
         envelope with the person's request, and nothing that reaches further.",
        door.name(),
        envelope.reach.says(),
        envelope.criteria[0].text,
        envelope.stop.join("; or "),
    );
    if envelope.reach == Reach::Probe {
        text.push_str(
            " Here you only read. To run or change something for a check, delegate it with mode \
             `edit`: that child works in a disposable copy of this folder, without the files that \
             Git ignores. Leave open what even the copy cannot show.",
        );
    }
    text
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_GOAL) {
        None => text.trim().into(),
        Some((end, _)) => format!("{}\n[the rest is left out]", text[..end].trim()),
    }
}

/// The person's request in their own words: the first since the door opened,
/// and the latest if the talk went on.
fn goal(items: &[Item], opened: usize) -> Option<String> {
    let mut said = items[opened..].iter().filter_map(|item| match &item.event {
        Entry::Words(message) if !message.text.trim().is_empty() => Some(message.text.as_str()),
        _ => None,
    });
    let first = cut(said.next()?);
    Some(match said.next_back() {
        Some(latest) => format!("{first}\nThe person's latest words: {}", cut(latest)),
        None => first,
    })
}

/// The envelope of the whole conversation, or none before a door opened.
pub(crate) fn envelope(items: &[Item], reach: Reach) -> Option<Envelope> {
    let (door, at) = standing(items).door?;
    Some(whole(door, reach, &goal(items, at)?))
}

/// The person's rules for the work, as a child reads them. How the agent speaks is
/// no part of [`Rules`], so none of it gets here.
fn held(rules: &Rules) -> Option<String> {
    let rules: Vec<_> = rules.notes().iter().map(|note| note.text.trim()).collect();
    (!rules.is_empty()).then(|| {
        let rules = rules.join("\n\n");
        format!("Rules of the conversation that gave you this task:\n\n{rules}")
    })
}

/// The first message of a child: its piece of the goal or of the envelope, and the
/// rules that hold for work. Without any of them the task stays as it is.
///
/// # Errors
/// Says what was asked for and is not there to give.
pub(crate) async fn brief(
    items: &[Item],
    spec: &WorkerSpec,
    plan: &PlanMode,
    goals: &Goals,
    rules: &Rules,
    kit: &(dyn Fn(&str) -> Option<Page> + Send + Sync),
) -> Result<Option<String>, String> {
    let rules = held(rules);
    let reach = plan.reach();
    let changes = match spec.mode {
        Some(WorkerMode::ReadOnly) => false,
        Some(WorkerMode::Edit) => true,
        None => (spec.tools.iter().flatten()).any(|tool| classify(tool) != Kind::Read),
    };
    let asked = match spec.mode {
        Some(WorkerMode::ReadOnly) => Reach::Look,
        // Where work is only tried out, a change belongs to the copy.
        _ if changes && reach == Reach::Probe => Reach::Probe,
        _ if changes => Reach::Act,
        _ => reach,
    };
    let refused = |wider: Wider| {
        format!(
            "Not started. {wider}. {} Ask for less, or tell the person which door the work needs.",
            reach.says()
        )
    };
    if asked > reach {
        let most = reach;
        return Err(refused(Wider::Reach { asked, most }));
    }
    let ask = |route, whole: &Envelope| Ask {
        reach: Some(asked),
        scope: (spec.folder.iter())
            .filter(|folder| !whole.scope.is_empty() && *folder != ".")
            .cloned()
            .collect(),
        ..Ask::new(route)
    };
    // A child with a kit of its own has it in its instructions. Any other works
    // with the one that this conversation opened for the task.
    let opened = |since: usize| {
        let wanted = spec.kit.is_none();
        let kind = wanted.then(|| psys_kit::contexts::current(&items[since..]));
        kind.flatten().and_then(|kind| kit(&kind))
    };
    let (slice, kit, skills) = match goals.step(&spec.name).await? {
        Some(Running {
            ledger,
            assignment,
            skills,
        }) => {
            let whole = &ledger.plan().envelope;
            let mut slice = ledger
                .slice(&assignment, ask(whole.route, whole))
                .map_err(refused)?;
            // The step says what is owed, and the call how to go about it.
            if let Some(task) = &mut slice.envelope.task {
                *task = format!("{task}\n\n{}", spec.task);
            }
            let begun = items.iter().rposition(|item| {
                matches!(&item.event, Entry::Note(name, note)
                    if name == crate::goals::NOTE && crate::goals::acted(&note.text))
            });
            (slice, opened(begun.unwrap_or(0)), skills)
        }
        None => match envelope(items, reach) {
            Some(whole) => {
                let mut slice = Slice::of(&whole, &spec.name, &spec.task, ask(whole.route, &whole))
                    .map_err(refused)?;
                slice.envelope.criteria.clone_from(&whole.criteria);
                let since = standing(items).door.map_or(0, |(_, at)| at);
                (slice, opened(since), Vec::new())
            }
            None => return Ok(rules.map(|rules| format!("{}\n\n{rules}", spec.task))),
        },
    };
    let slice = slice.with(kit, skills).map_err(|e| e.to_string())?;
    let text = slice.text();
    Ok(Some(match rules {
        Some(rules) => format!("{}\n\n{rules}\n", text.trim_end()),
        None => text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{At, Delivery, Message, MessageId, Note, RunId, Seen};

    fn items(events: &[(&str, &str)]) -> Vec<Item> {
        let event = |(seq, (kind, text)): (usize, &(&str, &str))| Item {
            seq: seq as u64,
            revision: 1,
            at: At(1),
            run: RunId(1),
            event: match *kind {
                "words" => Entry::Words(Message {
                    id: MessageId(seq as u64),
                    delivery: Delivery::Boundary,
                    text: (*text).into(),
                    files: vec![],
                }),
                name => Entry::Note(
                    name.into(),
                    Note {
                        text: (*text).into(),
                        from: vec![],
                        seen: Seen::ModelOnly,
                    },
                ),
            },
        };
        events.iter().enumerate().map(event).collect()
    }

    fn at(names: &[&str]) -> (Option<Door>, Reach) {
        let notes: Vec<_> = names.iter().map(|name| (*name, "")).collect();
        let now = standing(&items(&notes));
        (now.door.map(|(door, _)| door), now.reach)
    }

    #[test]
    fn only_host_notes_decide_which_door_is_open_and_how_far_it_reaches() {
        assert_eq!(at(&[]), (None, Reach::Act));
        assert_eq!(at(&["mode-plan"]), (None, Reach::Look));
        assert_eq!(at(&["mode-plan", "door-dw"]), (Some(Door::Dw), Reach::Look));
        assert_eq!(
            at(&["mode-plan", "door-dc"]),
            (Some(Door::Dc), Reach::Probe)
        );
        assert_eq!(at(&["door-dg"]), (Some(Door::Dg), Reach::Act));
        // A project's `dg` leaves plan mode on, and the person can turn it on too.
        assert_eq!(at(&["mode-plan", "door-dg"]), (Some(Door::Dg), Reach::Look));
        assert_eq!(at(&["door-dg", "mode-plan"]), (Some(Door::Dg), Reach::Look));
        assert_eq!(at(&["door-dc", "door-dw"]), (Some(Door::Dw), Reach::Look));
        // Ending plan mode leaves a door that only looks, and not the one that acts.
        assert_eq!(at(&["door-dw", "mode-default"]), (None, Reach::Act));
        let both = at(&["door-dg", "mode-plan", "mode-default"]);
        assert_eq!(both, (Some(Door::Dg), Reach::Act));
        assert_eq!(at(&["skill", "door-dx"]), (None, Reach::Act));
    }

    #[tokio::test]
    async fn a_piece_carries_the_goal_and_when_to_stop_and_never_reaches_further() {
        let goals = Goals::default();
        let talk = items(&[
            ("words", "Good morning."),
            ("door-dw", ""),
            ("words", "Why is the crane slow?"),
            ("words", "Look at the gears."),
        ]);
        let look = PlanMode::new(true);
        let mut spec = WorkerSpec::new("gears", "Count the teeth");
        let text = brief(&talk, &spec, &look, &goals, &Rules::default(), &|_| None)
            .await
            .unwrap()
            .unwrap();
        for part in [
            "Count the teeth",
            "This is one piece of: Why is the crane slow?",
            "Look at the gears.",
            "Read and search only. Change nothing.",
            "the answer would need a change",
        ] {
            assert!(text.contains(part), "{part} is missing:\n{text}");
        }
        assert!(!text.contains("Good morning"), "{text}");
        let again = brief(&talk, &spec, &look, &goals, &Rules::default(), &|_| None).await;
        assert_eq!(again, Ok(Some(text)));

        spec.mode = Some(WorkerMode::Edit);
        let refused = brief(&talk, &spec, &look, &goals, &Rules::default(), &|_| None)
            .await
            .unwrap_err();
        assert!(
            refused.contains("Act reaches further than Look"),
            "{refused}"
        );
        spec.mode = None;
        spec.tools = Some(vec!["read".into(), "shell".into()]);
        assert!(
            brief(&talk, &spec, &look, &goals, &Rules::default(), &|_| None)
                .await
                .is_err()
        );
        // The same request fits a door that tries things out, in the copy.
        look.probe();
        let talk = items(&[("door-dc", ""), ("words", "Does the crane turn?")]);
        let text = brief(&talk, &spec, &look, &goals, &Rules::default(), &|_| None)
            .await
            .unwrap()
            .unwrap();
        assert!(text.contains("only in the disposable copy"), "{text}");
        // Without a door nothing is added.
        assert_eq!(
            brief(
                &[],
                &spec,
                &PlanMode::default(),
                &goals,
                &Rules::default(),
                &|_| None
            )
            .await,
            Ok(None)
        );
    }
}
