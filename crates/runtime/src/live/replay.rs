// SPDX-License-Identifier: AGPL-3.0-only
use psyche_loop::{Event, Limits, Mark, Run, State};
use psyche_types::{Block, Entry, How, Item, Kind, MessageId, RunId, Stop};
use std::collections::{HashMap, HashSet};

// Result and Gone need the original marks. Only fill unresolved outcomes
// from recovery after replaying those events, before PowerOn can retry.
fn reconcile(run: &mut Run, pending: &mut Vec<(usize, How)>) {
    for (index, how) in pending.drain(..) {
        let Some((act, mark)) = run.acts.get_mut(index) else {
            continue;
        };
        match (how, act.kind, *mark) {
            (How::Cut, Kind::Read, Mark::Started(_)) => *mark = Mark::Cut,
            (
                How::Unknown,
                Kind::Outward,
                Mark::Proposed | Mark::Waiting | Mark::Answered | Mark::Ready(_) | Mark::Started(_),
            ) => *mark = Mark::Unknown,
            _ => {}
        }
    }
}

// A replacement request also contains placed words from the interrupted
// request. The reducer itself only knows the most recent reservation.
pub(super) fn acknowledge(run: &mut Run, event: &Event, placed: impl Iterator<Item = MessageId>) {
    if run.state != State::Thinking
        || !matches!(event,Event::Answered{attempt}|Event::Called{attempt,..} if *attempt==run.attempt)
    {
        return;
    }
    for id in placed {
        if Some(id) != run.reading
            && let Some(pos) = run.unread.iter().position(|(m, _)| *m == id)
        {
            run.unread.remove(pos);
            run.consumed.push(id);
        }
    }
}

// A follow-up can race the previous run's end. When it opens a run
// there is no earlier turn to wait for, even on replay of an old Go.
pub(super) fn reserve_opening(run: &mut Run) {
    if let [(id, _)] = run.unread.as_slice() {
        run.reading = Some(*id);
    }
}

pub(super) fn restore<'a>(
    bounds: Limits,
    run_id: RunId,
    items: &'a [Item],
    withdrawn: &HashSet<u64>,
    parked: &HashSet<u64>,
) -> (Run, HashMap<&'a str, usize>) {
    let mut run = Run::new(bounds);
    let mut placed = vec![];
    let mut calls = HashMap::new();
    let mut pending = vec![];
    for item in items.iter().filter(|i| i.run == run_id) {
        let event = match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                let mut index = run.acts.len();
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        calls.insert(id.as_str(), index);
                        index += 1;
                    }
                }
                continue;
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                if let Some(index) = calls.remove(id.as_str())
                    && matches!(how, How::Unknown | How::Cut)
                {
                    pending.push((index, *how));
                }
                continue;
            }
            Entry::ChildSettled(child) => {
                calls.remove(child.call_id.as_str());
                continue;
            }
            Entry::Placed(id) => {
                placed.push(*id);
                continue;
            }
            Entry::Words(m) => Event::Said {
                id: m.id,
                delivery: m.delivery,
            },
            Entry::Loop(e) => e.clone(),
            _ => continue,
        };
        if matches!(event,Event::Said{id,..} if withdrawn.contains(&id.0)) {
            continue;
        }
        acknowledge(&mut run, &event, placed.iter().copied());
        if event == Event::Go {
            reserve_opening(&mut run);
        }
        if event == Event::PowerOn {
            reconcile(&mut run, &mut pending);
        }
        if parked.contains(&item.seq) && event == Event::PowerOn {
            let deaths = (run.deaths, run.all_deaths);
            run.deaths = 0;
            run.all_deaths = 0;
            run.limits.deaths = u64::MAX;
            run.limits.all_deaths = u64::MAX;
            run.on(event);
            (run.deaths, run.all_deaths) = deaths;
            run.limits = bounds;
        } else {
            run.on(event);
        }
    }
    reconcile(&mut run, &mut pending);
    (run, calls)
}

#[test]
fn a_settled_unknown_survives_replay_without_settling_a_reused_call_id() {
    use psyche_types::{ActResult, Answer, At, Json};

    let proposal = |request| Entry::Answer {
        request,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Call {
                id: "same".into(),
                item_id: None,
                tool: "send".into(),
                args: Json("{}".into()),
            }],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    };
    let called = |attempt| {
        Entry::Loop(Event::Called {
            attempt,
            kinds: vec![Kind::Outward],
        })
    };
    let items: Vec<_> = [
        Entry::Loop(Event::Go),
        Entry::Loop(Event::Ready { attempt: 1 }),
        proposal(1),
        called(1),
        Entry::Loop(Event::Allowed { id: 0, rev: 0 }),
        // The settlement precedes PowerOn without a normal worker reply.
        ActResult::Unknown.into_entry("same".into()),
        Entry::Loop(Event::PowerOn),
        Entry::Loop(Event::Ready { attempt: 2 }),
        proposal(2),
        called(2),
        Entry::Loop(Event::PowerOn),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, event)| Item {
        seq: i as u64 + 1,
        at: At(0),
        revision: 1,
        run: RunId(1),
        event,
    })
    .collect();
    let bounds = Limits {
        turns: 4,
        retries: 1,
        deaths: 4,
        all_deaths: 8,
    };
    let (run, calls) = restore(bounds, RunId(1), &items, &HashSet::new(), &HashSet::new());
    assert_eq!(calls.get("same"), Some(&1));
    assert_eq!(run.state, State::Judging);
    assert_eq!(run.acts.len(), 2);
    assert_eq!(run.acts[0].1, Mark::Unknown);
    assert_eq!(run.acts[1].1, Mark::Proposed);
    assert_eq!(run.cur, 1);
}
