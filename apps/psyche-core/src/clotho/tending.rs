// SPDX-License-Identifier: AGPL-3.0-only
//! What the core does beside attached spaces: it carries what they found or came to into the
//! memory and into the queue of news. Declared spaces and those that somebody opened while the
//! conversation runs are tended alike.
use super::{field::Field, later::Later, minutes::Rounds};
use crate::{
    declared::{spaces::Attached, standing::Gate},
    session::Input,
};
use psys_behavior::notices::{Manner, Notices};
use psys_cognition::mind::external::Originals;
use psys_kit::{
    background::{Activities, Background},
    judgments::Judge,
    seat::CoreSeat,
};
use psys_outlets::{At, Cancel, Owner, outlets::SourceRef};
use psys_world::space::{
    Minutes,
    board::{Pinned, Reader},
    research::Research,
};
use std::{
    collections::BTreeSet,
    future::pending,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
};

/// How often it looks whether the folder was caught up with.
const SOON: Duration = Duration::from_millis(200);

/// The rooms that talk about real work or a supposition.
pub(crate) type Rooms = Vec<(String, Gate, Arc<Minutes>)>;

/// How the news of one space reaches the person.
#[derive(Default)]
pub(crate) struct How {
    pub manner: Manner,
    /// Says whether a conclusion is worth telling at all. Nobody asked for it.
    pub worth: Option<Judge>,
    /// Whether a room was over before this process, so that it changes only if somebody
    /// stops or starts it.
    pub once: bool,
    /// The line for somebody who comes back to the folder.
    pub back: Option<Back>,
}

pub(crate) struct Tending {
    pub seat: Arc<dyn CoreSeat>,
    pub home: Owner,
    /// The originals in the memory. Without them nothing is carried over.
    pub memory: Option<Arc<Originals>>,
    pub news: Option<Arc<Notices>>,
    /// Ends the rest of whoever goes through the notices.
    pub told: Arc<Notify>,
    /// Rings when a board was gone over.
    pub seen: Arc<Notify>,
    pub later: Option<Later>,
}

/// Runs until the background ends, woken with its workers.
pub(crate) fn beside<F: Future<Output = ()> + Send + 'static>(
    rt: &Handle,
    background: &mut Background,
    run: impl FnOnce(watch::Receiver<()>, Cancel) -> F,
) {
    let run = run(background.wake.subscribe(), background.cancel.clone());
    background.beside(rt.spawn(run));
}

impl Tending {
    /// Returns the minutes of the rooms.
    pub fn start(
        &self,
        rt: &Handle,
        background: &mut Background,
        attached: Attached,
        mut how: impl FnMut(&str) -> How,
    ) -> Rooms {
        let (seat, news) = (&self.seat, &self.news);
        for (space, owner, landed) in attached.watching {
            let research = self.later.clone().map(|(provider, plan)| {
                let gate = Arc::new(Gate::new(seat.clone(), owner.clone()));
                let stands = move || -> psys_outlets::BoxFuture<'static, _> {
                    let gate = gate.clone();
                    Box::pin(async move { Ok(gate.now().await?.ended.is_none()) })
                };
                Research::new(space.clone(), owner.clone(), seat.clone(), provider, plan)
                    .with_standing(Arc::new(stands))
            });
            let How { manner, back, .. } = how(space.id());
            let field = Field {
                space: space.id().into(),
                reality: space.reality(),
                gate: Gate::new(seat.clone(), owner.clone()),
                board: Reader::new(space, owner, seat.clone()),
                seat: seat.clone(),
                memory: (self.memory.clone()).map(|originals| (originals, self.home.clone())),
                notices: news.clone(),
                manner,
                back,
                seen: self.seen.clone(),
                landed,
                told: self.told.clone(),
                research,
                done: Default::default(),
            };
            beside(rt, background, |wakes, cancel| field.run(wakes, cancel));
        }
        let mut rooms = vec![];
        if let Some(notices) = news.clone().filter(|_| !attached.ended.is_empty()) {
            let taken_back = super::minutes::retract(notices, attached.ended);
            background.beside(rt.spawn(taken_back));
        }
        for (space, owner, minutes, ended) in attached.meeting {
            let id = space.id().to_owned();
            let gate = || Gate::new(seat.clone(), owner.clone());
            rooms.push((id.clone(), gate(), minutes.clone()));
            let Some(notices) = news.clone() else {
                continue;
            };
            let How {
                manner,
                worth,
                once,
                ..
            } = how(&id);
            let rounds = Rounds {
                space: id,
                minutes,
                gate: gate(),
                notices,
                manner,
                worth,
                once,
                ended,
                told: self.told.clone(),
            };
            beside(rt, background, |wakes, cancel| rounds.run(wakes, cancel));
        }
        rooms
    }
}

/// Greets somebody who comes back to a folder with one line about what changed meanwhile. It
/// does so once, and never after they have begun to work.
pub(crate) struct Back {
    pub events: SyncSender<Input>,
    pub activities: Activities,
    /// The worker that looks through the folder.
    pub engine: String,
    pub opened: At,
    /// The last message of the person as the conversation opened.
    pub arrival: Option<SourceRef>,
    pub over: AtomicBool,
    /// Whether the end of the first look was told already.
    pub rung: AtomicBool,
}

/// Ends once that is so, and only the first time. Whoever waits again would never rest.
async fn ring(rung: &AtomicBool, so: impl Fn() -> bool) {
    if rung.load(Ordering::Relaxed) {
        return pending().await;
    }
    while !so() {
        tokio::time::sleep(SOON).await;
    }
    rung.store(true, Ordering::Relaxed);
}

impl Back {
    /// Whether the worker went through the folder since the conversation opened.
    pub fn caught_up(&self) -> bool {
        let now = self.activities.of(&self.engine);
        now.is_some_and(|now| now.caught_up.is_some_and(|at| at >= self.opened))
    }

    /// Ends once the folder was gone through for the first time.
    pub async fn ready(&self) {
        if self.over.load(Ordering::Relaxed) {
            return pending().await;
        }
        ring(&self.rung, || self.caught_up()).await;
    }

    /// What changed while nobody was here, and was found only now. `all` was read once the folder
    /// was caught up with.
    pub async fn greet(&self, notices: &Notices, space: &str, all: &[Pinned]) {
        if self.over.load(Ordering::Relaxed) {
            return;
        }
        self.over.store(true, Ordering::Relaxed);
        let missed = (all.iter()).filter(|one| one.at < self.opened && one.since >= self.opened);
        let about: BTreeSet<_> = missed.map(|one| format!("{space}/{}", one.id)).collect();
        if about.is_empty() {
            return;
        }
        // What cannot be said now is still there for whoever asks.
        if let Ok(Some(line)) = notices.returned(&self.arrival, &about).await {
            let event = crate::protocol::Event::CheckIn {
                agent: line.agent,
                text: line.text,
            };
            let input = Input::Live(Box::new(event));
            crate::pieria::contacts::hand(&self.events, input).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that rests is never greeted about, and that must not keep anybody awake.
    #[tokio::test(start_paused = true)]
    async fn the_end_of_the_first_look_rings_once() {
        let rung = AtomicBool::new(false);
        let so = AtomicBool::new(false);
        let soon = || tokio::time::timeout(SOON * 3, ring(&rung, || so.load(Ordering::Relaxed)));
        assert!(soon().await.is_err());
        so.store(true, Ordering::Relaxed);
        assert!(soon().await.is_ok());
        assert!(soon().await.is_err());
    }
}
