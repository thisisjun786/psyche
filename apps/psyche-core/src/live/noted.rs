// SPDX-License-Identifier: AGPL-3.0-only
//! Lines of the advisor on their way to the person. The writer of a session is
//! ahead of what the person sees, so a line waits for the words it speaks about.
use crate::{protocol::Event, session::Input};
use psys_kit::advisor::About;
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

struct Line {
    run: RunId,
    about: About,
    text: String,
    /// The effort that the line suggests.
    effort: Option<String>,
}

#[derive(Default)]
struct State {
    waiting: Vec<Line>,
    /// Runs whose end has been shown. A later line has nothing to wait for.
    over: HashSet<RunId>,
}

impl Line {
    fn event(self) -> Event {
        Event::Advice {
            run: self.run.0.to_string(),
            text: self.text,
            effort: self.effort,
        }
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
    pub fn tell(&self, run: RunId, about: About, text: &str) {
        self.suggest(run, about, text, None);
    }

    /// Like `tell`, and a screen can show the suggested effort in its own way.
    pub fn suggest(&self, run: RunId, about: About, text: &str, effort: Option<&str>) {
        let line = Line {
            run,
            about,
            text: text.into(),
            effort: effort.map(Into::into),
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.over.contains(&run) {
            state.waiting.push(line);
            return;
        }
        let input = Input::live(line.event());
        if let Err(TrySendError::Disconnected(_)) = self.events.try_send(input) {
            eprintln!("Note: {text}");
        }
    }

    /// What to show right before this event of `run`. The writer may already have
    /// said more, and that waits for its own place.
    pub fn before(&self, run: RunId, kind: &EventKind) -> Vec<Event> {
        let act = match kind {
            EventKind::Ended { .. } => None,
            EventKind::ToolStarted { call, .. } | EventKind::Question { call, .. } => {
                Some(About::Act(call.act.id))
            }
            _ => return vec![],
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if act.is_none() {
            state.over.insert(run);
        }
        let due = |line: &mut Line| line.run == run && act.is_none_or(|act| act == line.about);
        let due = state.waiting.extract_if(.., due);
        due.map(Line::event).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(run: RunId, text: &str, effort: Option<&str>) -> Event {
        Event::Advice {
            run: run.0.to_string(),
            text: text.into(),
            effort: effort.map(Into::into),
        }
    }

    #[test]
    fn a_line_comes_right_before_what_it_is_about_and_a_late_one_goes_out_alone() {
        let (events, shown) = std::sync::mpsc::sync_channel(4);
        let (noted, run) = (Noted::new(events), RunId(1));
        // The writer is done before the person sees the first call.
        noted.tell(run, About::Act(2), "call");
        noted.suggest(run, About::Turn, "answer", Some("high"));
        assert!(shown.try_recv().is_err());
        let start = |id| EventKind::ToolStarted {
            call_id: "c".into(),
            call: psys_types::Call {
                act: psys_types::Act {
                    id,
                    rev: 0,
                    kind: psys_types::Kind::Outward,
                },
                tool: "shell".into(),
                args: "{}".into(),
            },
            proposed: 1,
        };
        assert!(noted.before(run, &start(1)).is_empty());
        assert_eq!(noted.before(run, &start(2)), [event(run, "call", None)]);
        let end = EventKind::Ended {
            why: "done".into(),
            answer: None,
        };
        assert_eq!(
            noted.before(run, &end),
            [event(run, "answer", Some("high"))]
        );
        noted.tell(run, About::Turn, "late");
        assert!(matches!(shown.try_recv(), Ok(Input::Live(e)) if *e == event(run, "late", None)));
    }
}
