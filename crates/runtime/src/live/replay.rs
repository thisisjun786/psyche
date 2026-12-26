// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_loop::{Event, Limits, Run, State};
use psyche_types::{Entry, Item, MessageId, RunId};
use std::collections::HashSet;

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

pub(super) fn restore(
    bounds: Limits,
    run_id: RunId,
    items: &[Item],
    withdrawn: &HashSet<u64>,
    parked: &HashSet<u64>,
) -> Run {
    let mut run = Run::new(bounds);
    let mut placed = vec![];
    for item in items.iter().filter(|i| i.run == run_id) {
        let event = match &item.event {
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
    run
}
