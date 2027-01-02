// SPDX-License-Identifier: AGPL-3.0-only
//! The one line in which the background work of every space waits for its model. The core says
//! who goes first, and this keeps the order. While the person's own work runs, nothing in the
//! line is sent, and what was on its way stops at once.
use psys_outlets::Cancel;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep_until},
};

/// Who goes first behind the person, whose own work is never in the line. An earlier one goes
/// before a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// A review or an experiment that the person asked for.
    Asked,
    /// A change in the real world that cannot wait.
    Pressing,
    /// Everyday gathering, rooms that opened by themselves and deep research.
    Everyday,
    /// Daily life in fiction.
    Fiction,
}

/// What somebody in the line is there for.
#[derive(Clone, Debug)]
pub struct Errand {
    pub rank: Rank,
    /// The space. Those of one rank take turns by this name.
    pub who: String,
    pub model: String,
}

/// Copies are the same line.
#[derive(Clone)]
pub struct Line(Arc<Inner>);

struct Inner {
    places: usize,
    state: Mutex<State>,
    moved: Notify,
}

#[derive(Default)]
struct State {
    persons: usize,
    /// Counts arrivals and departures, so that it also says who was served last.
    clock: u64,
    serving: BTreeMap<u64, Cancel>,
    waiting: BTreeMap<u64, Errand>,
    served: BTreeMap<String, u64>,
    /// When a provider that asked for time may be asked again, by model.
    rests: BTreeMap<String, Instant>,
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Who may go now.
    fn first(&self, places: usize, now: Instant) -> Option<u64> {
        if self.persons > 0 || self.serving.len() >= places {
            return None;
        }
        let ready = |errand: &Errand| self.rests.get(&errand.model).is_none_or(|at| *at <= now);
        let ready = self.waiting.iter().filter(|(_, errand)| ready(errand));
        let order = |(id, errand): &(&u64, &Errand)| {
            let last = self.served.get(&errand.who).copied().unwrap_or_default();
            (errand.rank, last, **id)
        };
        ready.min_by_key(order).map(|(id, _)| *id)
    }
}

impl Default for Line {
    /// One at a time.
    fn default() -> Self {
        Self::new(1)
    }
}

impl Line {
    /// `places` is how many may be at their model at once.
    #[must_use]
    pub fn new(places: usize) -> Self {
        Self(Arc::new(Inner {
            places: places.max(1),
            state: Mutex::default(),
            moved: Notify::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The person's own work begins. Everything at a model stops, and nothing goes on until the
    /// last of these is dropped.
    #[must_use = "dropping it lets the line go on"]
    pub fn person(&self) -> Person {
        let stopped: Vec<_> = {
            let mut state = self.state();
            state.persons += 1;
            state.serving.values().cloned().collect()
        };
        for cancel in stopped {
            cancel.cancel();
        }
        Person(self.clone())
    }

    fn join(&self, errand: Errand) -> Waiting {
        let mut state = self.state();
        let id = state.tick();
        state.waiting.insert(id, errand);
        drop(state);
        Waiting {
            line: self.clone(),
            id,
        }
    }

    /// A place, if it is this one's turn right now.
    #[must_use]
    pub fn try_enter(&self, errand: Errand) -> Option<Place> {
        self.join(errand).take()
    }

    /// Waits for a place for as long as it takes. Whoever waits has tried nothing.
    pub async fn enter(&self, errand: Errand) -> Place {
        let model = errand.model.clone();
        let waiting = self.join(errand);
        loop {
            let moved = self.0.moved.notified();
            let mut moved = std::pin::pin!(moved);
            moved.as_mut().enable();
            // Read before the try, so that a rest which ends right after it still wakes this one.
            let rest = self.state().rests.get(&model).copied();
            let rest = rest.filter(|at| *at > Instant::now());
            if let Some(place) = waiting.take() {
                return place;
            }
            tokio::select! {
                () = moved => {}
                () = sleep_until(rest.unwrap_or_else(Instant::now)), if rest.is_some() => {
                    self.0.moved.notify_waiters();
                }
            }
        }
    }

    /// Whether the person's own work runs.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.state().persons > 0
    }

    /// The provider of this model asked for time, so nobody in the line asks it sooner.
    pub fn rest(&self, model: &str, wait: Duration) {
        let Some(until) = Instant::now().checked_add(wait) else {
            return;
        };
        let mut state = self.state();
        let rest = state.rests.entry(model.into()).or_insert(until);
        *rest = until.max(*rest);
    }

    #[must_use]
    pub fn resting(&self, model: &str) -> bool {
        let state = self.state();
        state
            .rests
            .get(model)
            .is_some_and(|at| *at > Instant::now())
    }
}

/// The person's own work, while it runs.
pub struct Person(Line);

impl Drop for Person {
    fn drop(&mut self) {
        self.0.state().persons -= 1;
        self.0.0.moved.notify_waiters();
    }
}

struct Waiting {
    line: Line,
    id: u64,
}

impl Waiting {
    fn take(&self) -> Option<Place> {
        let mut state = self.line.state();
        if state.first(self.line.0.places, Instant::now()) != Some(self.id) {
            return None;
        }
        let who = state.waiting.remove(&self.id)?.who;
        let cancel = Cancel::default();
        state.serving.insert(self.id, cancel.clone());
        Some(Place {
            line: self.line.clone(),
            id: self.id,
            who,
            cancel,
        })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        // Somebody behind it may be next, whether it went or gave up.
        self.line.state().waiting.remove(&self.id);
        self.line.0.moved.notify_waiters();
    }
}

/// Leave to ask a model. Dropping it lets the next one go.
pub struct Place {
    line: Line,
    id: u64,
    who: String,
    /// Set once the person needs the place. Work whose outcome would then be unknown, such as a
    /// hand-in on its way, may finish instead.
    pub cancel: Cancel,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = self.line.state();
        state.serving.remove(&self.id);
        let now = state.tick();
        state.served.insert(std::mem::take(&mut self.who), now);
        drop(state);
        self.line.0.moved.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errand(rank: Rank, who: &str) -> Errand {
        Errand {
            rank,
            who: who.into(),
            model: format!("model of {who}"),
        }
    }

    /// Lets each go `rounds` times and tells the order.
    async fn order(line: &Line, all: &[(Rank, &'static str)], rounds: usize) -> Vec<&'static str> {
        let held = line.person();
        let went = Arc::new(Mutex::new(vec![]));
        let jobs: Vec<_> = all
            .iter()
            .map(|&(rank, who)| {
                let (line, went) = (line.clone(), went.clone());
                tokio::spawn(async move {
                    for _ in 0..rounds {
                        let place = line.enter(errand(rank, who)).await;
                        went.lock().unwrap().push(who);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        // The next one is asked for while this one is still there.
                        let next = line.clone();
                        let next = tokio::spawn(async move {
                            drop(next.enter(errand(rank, who)).await);
                        });
                        tokio::task::yield_now().await;
                        next.abort();
                        drop(place);
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(went.lock().unwrap().is_empty(), "the person goes first");
        drop(held);
        for job in jobs {
            job.await.unwrap();
        }
        went.lock().unwrap().clone()
    }

    #[tokio::test(start_paused = true)]
    async fn the_line_goes_by_rank_and_then_by_turns() {
        let line = Line::default();
        let all = [
            (Rank::Fiction, "village"),
            (Rank::Everyday, "field"),
            (Rank::Pressing, "alarm"),
            (Rank::Asked, "review"),
        ];
        assert_eq!(
            order(&line, &all, 1).await,
            ["review", "alarm", "field", "village"]
        );
        let all = [(Rank::Everyday, "north"), (Rank::Everyday, "south")];
        let went = order(&line, &all, 3).await;
        let turns = went.chunks(2).all(|pair| pair[0] != pair[1]);
        assert!(turns, "{went:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_stops_everyone_at_a_model_and_nobody_goes_until_the_last_one_left() {
        let line = Line::new(2);
        let field = line.try_enter(errand(Rank::Everyday, "field")).unwrap();
        let village = line.try_enter(errand(Rank::Fiction, "village")).unwrap();
        assert!(line.try_enter(errand(Rank::Asked, "review")).is_none());
        let (talk, work) = (line.person(), line.person());
        assert!(field.cancel.is_cancelled() && village.cancel.is_cancelled());
        drop((field, village, talk));
        assert!(line.try_enter(errand(Rank::Asked, "review")).is_none());
        drop(work);
        assert!(line.try_enter(errand(Rank::Asked, "review")).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_that_asks_for_time_gets_it_from_everyone_and_holds_up_no_other() {
        let line = Line::default();
        let from = Instant::now();
        line.rest("model of field", Duration::from_secs(30));
        // A shorter wish takes nothing back.
        line.rest("model of field", Duration::from_secs(1));
        assert!(line.resting("model of field"));
        let other = line.enter(errand(Rank::Fiction, "village")).await;
        assert_eq!(from.elapsed(), Duration::ZERO);
        drop(other);
        // Both wait for the same model, and the rank still holds once it may be asked again.
        let same = |rank, who| Errand {
            model: "model of field".into(),
            ..errand(rank, who)
        };
        let later = line.enter(same(Rank::Fiction, "village"));
        let sooner = line.enter(same(Rank::Asked, "review"));
        let (mut later, sooner) = (std::pin::pin!(later), std::pin::pin!(sooner));
        tokio::select! {
            biased;
            _ = &mut later => panic!("out of turn"),
            place = sooner => drop(place),
        }
        assert_eq!(from.elapsed(), Duration::from_secs(30));
        drop(later.await);
    }

    struct Silent;
    impl psys_outlets::model::Model for Silent {
        fn wire(
            &self,
            _: &psys_types::Request,
        ) -> Result<psys_types::Wire, psys_types::ModelError> {
            unreachable!()
        }
        fn send<'a>(
            &'a self,
            _: &'a psys_types::Wire,
            _: &'a Cancel,
        ) -> psys_outlets::BoxFuture<
            'a,
            Result<Box<dyn psys_outlets::model::Answering + 'a>, psys_types::ModelError>,
        > {
            unreachable!()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_place_kept_for_one_model_opens_no_way_to_another_that_rests() {
        let line = Line::default();
        let host = crate::host::private::PrivateHost::new(Arc::new(Silent), 1);
        let host = host.in_line(line.clone(), Rank::Asked, "field");
        line.rest("large", Duration::from_secs(30));
        host.turn("small").await;
        assert!(host.admit("large").is_err());
        host.turn("small").await;
        assert!(host.admit("other").is_ok_and(|place| place.is_some()));
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_gives_up_waiting_is_in_nobodys_way() {
        let line = Line::default();
        let place = line.try_enter(errand(Rank::Everyday, "field")).unwrap();
        let gone = tokio::time::timeout(
            Duration::from_secs(1),
            line.enter(errand(Rank::Asked, "review")),
        );
        assert!(gone.await.is_err());
        drop(place);
        assert!(line.try_enter(errand(Rank::Fiction, "village")).is_some());
    }
}
