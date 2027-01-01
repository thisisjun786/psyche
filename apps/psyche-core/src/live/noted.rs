// SPDX-License-Identifier: AGPL-3.0-only
//! Lines of the advisor on their way to the person. The writer of a session is
//! ahead of what the person sees, so a line waits for the words it speaks about.
use crate::{protocol::Event, session::Input};
use psys_runtime::EventKind;
use psys_types::RunId;
use std::{
    collections::HashSet,
    sync::{
        Mutex, PoisonError,
        mpsc::{SyncSender, TrySendError},
    },
};

pub(crate) struct Noted {
    events: SyncSender<Input>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    waiting: Vec<(RunId, String)>,
    /// Runs whose end has been shown. A later line has nothing to wait for.
    over: HashSet<RunId>,
}

fn event(run: RunId, text: String) -> Event {
    Event::Advice {
        run: run.0.to_string(),
        text,
    }
}

impl Noted {
    pub fn new(events: SyncSender<Input>) -> Self {
        Self {
            events,
            state: Mutex::default(),
        }
    }

    /// Returns at once. Without room for it the line is dropped, as it is only
    /// advice. Nobody reads the events of a program that is about to end.
    pub fn tell(&self, run: RunId, text: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.over.contains(&run) {
            state.waiting.push((run, text.into()));
            return;
        }
        let input = Input::live(event(run, text.into()));
        if let Err(TrySendError::Disconnected(_)) = self.events.try_send(input) {
            eprintln!("Note: {text}");
        }
    }

    /// What to show right before this event of `run`.
    pub fn before(&self, run: RunId, kind: &EventKind) -> Vec<Event> {
        let ended = matches!(kind, EventKind::Ended { .. });
        if !ended && !matches!(kind, EventKind::ToolStarted { .. }) {
            return vec![];
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if ended {
            state.over.insert(run);
        }
        let waiting = std::mem::take(&mut state.waiting);
        waiting
            .into_iter()
            .map(|(run, text)| event(run, text))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_follows_the_words_it_is_about_and_a_late_one_goes_out_alone() {
        let (events, shown) = std::sync::mpsc::sync_channel(4);
        let (noted, run) = (Noted::new(events), RunId(1));
        noted.tell(run, "first");
        assert!(shown.try_recv().is_err());
        assert!(
            noted
                .before(run, &EventKind::Text("words".into()))
                .is_empty()
        );
        let end = EventKind::Ended {
            why: "done".into(),
            answer: None,
        };
        assert_eq!(noted.before(run, &end), [event(run, "first".into())]);
        noted.tell(run, "late");
        assert!(matches!(shown.try_recv(), Ok(Input::Live(e)) if *e == event(run, "late".into())));
    }
}
