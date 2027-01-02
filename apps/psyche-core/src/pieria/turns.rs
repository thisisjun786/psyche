// SPDX-License-Identifier: AGPL-3.0-only
//! Promised work that is due. A turn of the agent does it in an open
//! conversation, with the permissions of that conversation.
//!
//! The ledger of deliveries lets each turn start once. Which session has it is
//! recorded before it starts, so if a program ends on the way, the journal of that
//! session says what happened. Nothing that may have begun starts again.
use super::{
    contacts::hand,
    reports::{ELSEWHERE_MS, Mail, Postman, SCREEN_MS},
};
use crate::{
    live::Wall,
    protocol::{Event, Request},
    session::Input,
};
use psys_backend::{
    Error,
    channel::{Channels, Outbound, Place, Sends},
    delivery::{Deliveries, Delivery, Found, Receipt, Sent, State},
};
use psys_behavior::contacts::{Outcome, Promised, Room, Shown};
use psys_model::Clock as _;
use psys_outlets::{
    BoxFuture,
    rows::{Change, RowStore, again, read},
};
use psys_session_journal::Sessions;
use psys_types::{Entry, RunId, SessionKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::oneshot;

/// A turn of the agent under its name in the ledger.
const TURN: &str = "turn";
const HOLDERS: &str = "turn/holder/";
/// Look again this soon while the conversation is busy with something else.
const BUSY_MS: u64 = 1_000;

/// The end of a turn that has started. Dropped without a word, nobody knows it.
type End = oneshot::Receiver<()>;

/// A request to start the turn that keeps one promise. It never crosses the wire.
#[derive(Clone)]
pub struct Due {
    pub(crate) promise: String,
    /// What opens the turn. The journal is searched for it after a crash.
    pub(crate) words: String,
    begun: Arc<Mutex<Option<oneshot::Sender<Option<End>>>>>,
}

impl Due {
    fn new(promise: &str) -> (Self, oneshot::Receiver<Option<End>>) {
        let (begun, started) = oneshot::channel();
        let due = Self {
            promise: promise.into(),
            words: words(promise),
            begun: Arc::new(Mutex::new(Some(begun))),
        };
        (due, started)
    }

    fn answer(&self, end: Option<End>) {
        let mut begun = self.begun.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(begun) = begun.take() {
            let _ = begun.send(end);
        }
    }

    /// Certainly nothing has started.
    pub(crate) fn busy(&self) {
        self.answer(None);
    }

    pub(crate) fn started(&self, end: End) {
        self.answer(Some(end));
    }
}

impl std::fmt::Debug for Due {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Due").field(&self.promise).finish()
    }
}

impl PartialEq for Due {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.begun, &other.begun)
    }
}

impl Eq for Due {}

/// The message that opens the turn. It is quoted, because the person did not write
/// it. The work itself stands beside it as a note and falls with its source.
fn words(promise: &str) -> String {
    let id = Mail::id(promise);
    let id = id.get(..23).unwrap_or(&id);
    format!("> A promise of yours is due now ({id}).")
}

/// The run that keeps a promise in this conversation, and who waits for its end.
#[derive(Default)]
pub(crate) struct Turn(Mutex<Runs>);

#[derive(Default)]
struct Runs {
    /// The last run that ended.
    last: u64,
    own: Option<(RunId, oneshot::Sender<()>)>,
}

impl Turn {
    /// The end of `run`, which may have come already.
    pub fn watch(&self, run: RunId) -> End {
        let (end, over) = oneshot::channel();
        let mut turn = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if turn.last >= run.0 {
            let _ = end.send(());
        } else {
            turn.own = Some((run, end));
        }
        over
    }

    /// Say that `run` ended. Returns whether it kept a promise.
    pub fn ended(&self, run: RunId) -> bool {
        let mut turn = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        turn.last = turn.last.max(run.0);
        let Some((_, end)) = turn.own.take_if(|(own, _)| *own == run) else {
            return false;
        };
        let _ = end.send(());
        true
    }
}

/// The session that an attempt went to.
#[derive(Serialize, Deserialize)]
struct Holder {
    session: String,
    attempt: u32,
}

/// What the journal of a session says about the turn.
#[derive(Debug, PartialEq, Eq)]
enum Trace {
    Absent,
    Unfinished,
    Ended,
}

fn trace(db: &Sessions, key: &SessionKey, words: &str) -> Option<Trace> {
    let items = db.entries(key).ok()?.items;
    let run = items.iter().find_map(|item| match &item.event {
        Entry::Words(message) if message.text == words => Some(item.run),
        _ => None,
    });
    let Some(run) = run else {
        return Some(Trace::Absent);
    };
    let ended =
        |item: &psys_types::Item| item.run == run && matches!(item.event, Entry::Ended { .. });
    Some(match items.iter().any(ended) {
        true => Trace::Ended,
        false => Trace::Unfinished,
    })
}

/// Where the work on a promise stands before this conversation takes it.
enum Before {
    /// It may start.
    Free,
    /// A conversation has it, or had it until it was done.
    Done,
    Later(u64),
    /// It began, and nobody can tell how far it came.
    Unsure,
}

/// What [`Postman`] remembers about turns.
#[derive(Default)]
pub(crate) struct Turns {
    pub turn: Turn,
    /// Promises whose turn runs here.
    running: Mutex<BTreeSet<String>>,
    /// The client of this conversation takes no turns. Reports still come here.
    declined: Arc<AtomicBool>,
}

impl Turns {
    fn running(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Postman {
    /// Whether the work belongs to this conversation now: the one that promised
    /// it, or, once that is closed, the home chat of a running gateway or else the
    /// next one that is open. What a chat promised stays with that chat.
    fn takes(&self, promise: &Promised) -> bool {
        if !self.stays || self.turns.declined.load(Ordering::Relaxed) {
            return false;
        }
        if promise.origin.is_some() {
            return promise.origin == self.origin;
        }
        let made = promise.session.as_deref();
        if made == Some(&self.key.name) {
            return true;
        }
        if made.is_some_and(|made| self.held(made)) {
            return false;
        }
        let gateway = self.standing();
        match gateway.home.filter(|_| gateway.running) {
            Some(home) => self.origin == Some(home.key()),
            None => true,
        }
    }

    /// Whether another program has this session open.
    fn held(&self, session: &str) -> bool {
        let name = session.into();
        let owner = self.key.owner.clone();
        // A session that was deleted is not open.
        self.db.held(&SessionKey { owner, name }).unwrap_or(false)
    }

    /// Start the turn that keeps this promise, unless it belongs elsewhere, has
    /// begun already or has to wait. It goes on beside the other reports.
    pub async fn act(self: &Arc<Self>, room: &Arc<Room>, promise: Promised) -> Shown {
        if self.turns.running().contains(&promise.promise)
            || !room.speaks_as(&promise.agent)
            || !self.takes(&promise)
        {
            return Shown::Later(ELSEWHERE_MS);
        }
        match self.take_up(room, &promise).await {
            Ok(shown) => shown,
            Err(cause) => {
                eprintln!("psyche: cannot start promised work now ({cause})");
                Shown::Later(ELSEWHERE_MS)
            }
        }
    }

    async fn take_up(
        self: &Arc<Self>,
        room: &Arc<Room>,
        promise: &Promised,
    ) -> Result<Shown, Error> {
        match self.before(promise).await? {
            Before::Free => {}
            Before::Done => return Ok(Shown::Yes),
            Before::Later(ms) => return Ok(Shown::Later(ms)),
            Before::Unsure => return self.unsure(room, promise).await,
        }
        if room.answering().unwrap_or(true) {
            return Ok(Shown::Later(BUSY_MS));
        }
        let (told, started) = oneshot::channel();
        let gone = Arc::new(AtomicBool::new(false));
        let starter = Starter {
            postman: self.clone(),
            promise: promise.promise.clone(),
            told: Mutex::new(Some(told)),
            gone: gone.clone(),
            declined: self.turns.declined.clone(),
        };
        let mut channels = Channels::default();
        channels.add_sender(Arc::new(starter))?;
        let (postman, room, name) = (self.clone(), room.clone(), promise.promise.clone());
        self.turns.running().insert(name.clone());
        tokio::spawn(async move {
            let id = Mail::id(&name);
            let sent = channels
                .deliver(&postman.mail.store, &id, &|| Wall.now())
                .await;
            // Without the sender, whoever still waits learns that nothing started.
            drop(channels);
            let here = Some(postman.key.name.as_str());
            let recorded = match sent {
                Ok(Delivery {
                    state: State::Delivered(_),
                    ..
                }) => room.reported(&name, here, Outcome::Arrived).await,
                Ok(_) | Err(Error::InFlight | Error::NotYet(_) | Error::CheckFirst) => Ok(()),
                Err(cause) => {
                    eprintln!("psyche: cannot record a turn for a promise ({cause})");
                    Ok(())
                }
            };
            if let Err(cause) = recorded {
                // The ledger knows the end, so the next look records it.
                eprintln!("psyche: cannot record that a promise was kept ({cause})");
            }
            postman.turns.running().remove(&name);
        });
        let started = started.await.is_ok();
        Ok(if gone.load(Ordering::Relaxed) {
            Shown::Gone
        } else if started {
            Shown::Later(ELSEWHERE_MS)
        } else {
            Shown::Later(BUSY_MS)
        })
    }

    async fn before(&self, promise: &Promised) -> Result<Before, Error> {
        let (ledger, now) = (Deliveries::new(&self.mail.store), Wall.now());
        let id = &Mail::id(&promise.promise);
        // After a restore only the ledger outside knows this.
        if ledger.arrived(id, now).await?.is_some() {
            return Ok(Before::Done);
        }
        if ledger.get(id).await?.is_none() {
            let place = Place {
                channel: TURN.into(),
                room: self.key.name.clone(),
                topic: None,
            };
            ledger.enqueue(id, &Mail::letter(place), now).await?;
        }
        let delivery = ledger.caught_up(id, now).await?;
        let under_way = match &delivery.state {
            State::Planned => return Ok(Before::Free),
            State::Failed {
                retry_ms: Some(at), ..
            } => {
                let wait = at.saturating_sub(now.0);
                return Ok(match wait {
                    0 => Before::Free,
                    ms => Before::Later(ms.min(ELSEWHERE_MS)),
                });
            }
            State::Delivered(_) => return Ok(Before::Done),
            State::Dispatching => true,
            State::Uncertain { .. } => false,
            State::Failed { .. } | State::Cancelled | State::Altered { .. } => {
                return Ok(Before::Unsure);
            }
        };
        // Who had it writes that down before the turn starts.
        let holder = read::<Holder>(&self.mail.store, &format!("{HOLDERS}{id}")).await?;
        let holder = holder.map(|(_, holder)| holder);
        let Some(holder) = holder.filter(|holder| holder.attempt == delivery.attempts) else {
            if !under_way {
                return Ok(Before::Unsure);
            }
            let left = (delivery.changed_ms + SCREEN_MS).saturating_sub(now.0);
            if left > 0 {
                return Ok(Before::Later(left.min(ELSEWHERE_MS)));
            }
            self.free(&delivery).await?;
            return Ok(Before::Free);
        };
        let here = holder.session == self.key.name;
        if !here && self.held(&holder.session) {
            return Ok(Before::Later(ELSEWHERE_MS));
        }
        let key = SessionKey {
            owner: self.key.owner.clone(),
            name: holder.session.clone(),
        };
        Ok(match trace(&self.db, &key, &words(&promise.promise)) {
            Some(Trace::Absent) => {
                self.free(&delivery).await?;
                Before::Free
            }
            Some(Trace::Ended) => {
                self.done(&delivery, holder.session).await?;
                Before::Done
            }
            // The session takes an unfinished turn up again when it opens. An act
            // with an unknown outcome waits there for the person.
            Some(Trace::Unfinished) if here => {
                self.done(&delivery, holder.session).await?;
                Before::Done
            }
            Some(Trace::Unfinished) | None => Before::Unsure,
        })
    }

    /// The journal shows that this attempt never started.
    async fn free(&self, delivery: &Delivery) -> Result<(), Error> {
        let ledger = Deliveries::new(&self.mail.store);
        let (id, attempt, now) = (&delivery.id, delivery.attempts, Wall.now());
        if delivery.state == State::Dispatching {
            let sent = Sent::Refused {
                reason: "the turn did not start".into(),
                retry_after_ms: Some(0),
            };
            ledger.settle(id, attempt, sent, now).await?;
        } else {
            ledger.resolve(id, attempt, Found::Absent, now).await?;
        }
        Ok(())
    }

    async fn done(&self, delivery: &Delivery, session: String) -> Result<(), Error> {
        let (ledger, now) = (Deliveries::new(&self.mail.store), Wall.now());
        let receipt = Receipt {
            message: session,
            at_ms: now.0,
        };
        let sent = Sent::Delivered(receipt);
        ledger
            .settle(&delivery.id, delivery.attempts, sent, now)
            .await?;
        Ok(())
    }

    /// Tell the person that the work began and may not be done. It is not repeated.
    async fn unsure(&self, room: &Room, promise: &Promised) -> Result<Shown, Error> {
        let event = Event::Report {
            promise: promise.promise.clone(),
            agent: promise.agent.clone(),
            due_ms: promise.due_ms,
            text: format!(
                "The work on this promise began, and nobody can tell how far it came. It was not started again: {}",
                promise.text
            ),
            notify: promise.notify,
        };
        let (done, shown) = oneshot::channel();
        let read = hand(&self.events, Input::Shown(Box::new(event), done)).await;
        if !read || shown.await.is_err() {
            return Ok(Shown::Gone);
        }
        let here = Some(self.key.name.as_str());
        let told = room.reported(&promise.promise, here, Outcome::Unsure).await;
        if let Err(cause) = told {
            eprintln!("psyche: cannot record the end of promised work ({cause})");
            return Ok(Shown::Later(ELSEWHERE_MS));
        }
        let (ledger, now) = (Deliveries::new(&self.mail.store), Wall.now());
        let id = Mail::id(&promise.promise);
        if let Some(delivery) = ledger.get(&id).await?
            && delivery.state == State::Dispatching
        {
            let reason = "the conversation ended during the turn".into();
            let lost = Sent::Unknown { reason };
            ledger.settle(&id, delivery.attempts, lost, now).await?;
        }
        // It may have ended already, and then that stands.
        let _ = ledger.give_up(&id, now).await;
        Ok(Shown::Later(BUSY_MS))
    }
}

/// Starts the turn for the delivery that was just claimed.
struct Starter {
    postman: Arc<Postman>,
    promise: String,
    /// Told once the turn runs. Dropped if it never does.
    told: Mutex<Option<oneshot::Sender<()>>>,
    /// Nobody reads the events of this conversation any more.
    gone: Arc<AtomicBool>,
    /// See [`Turns`].
    declined: Arc<AtomicBool>,
}

impl Starter {
    /// Record who has the attempt. Returns whether it is still this one.
    async fn hold(&self, id: &str) -> Result<bool, Error> {
        let store = &self.postman.mail.store;
        let ledger = Deliveries::new(store);
        let Some(claimed) = ledger.get(id).await? else {
            return Ok(false);
        };
        let holder = Holder {
            session: self.postman.key.name.clone(),
            attempt: claimed.attempts,
        };
        let key = format!("{HOLDERS}{id}");
        let once = async || {
            let old = store.get(&key).await?.map_or(0, |row| row.version);
            store
                .commit(vec![Change::put(key.clone(), old, &holder)?])
                .await?;
            Ok::<_, Error>(())
        };
        again!(Error, once())?;
        let still = ledger.get(id).await?;
        Ok(still.is_some_and(|d| d.state == State::Dispatching && d.attempts == holder.attempt))
    }
}

impl Sends for Starter {
    fn name(&self) -> &str {
        TURN
    }

    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let refused = |reason: &str| Sent::Refused {
                reason: reason.into(),
                retry_after_ms: Some(0),
            };
            match self.hold(id).await {
                Ok(true) => {}
                Ok(false) => return refused("another conversation took it"),
                Err(cause) => return refused(&cause.to_string()),
            }
            let (due, begun) = Due::new(&self.promise);
            let read = hand(&self.postman.events, Input::Due(due)).await;
            let end = match begun.await {
                Ok(Some(end)) if read => end,
                Ok(None) => return refused("the conversation is busy"),
                _ => {
                    let flag = if read { &self.declined } else { &self.gone };
                    flag.store(true, Ordering::Relaxed);
                    return refused("nobody takes turns here");
                }
            };
            let told = self
                .told
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(told) = told {
                let _ = told.send(());
            }
            match end.await {
                Ok(()) => Sent::Delivered(Receipt {
                    message: self.postman.key.name.clone(),
                    at_ms: Wall.now().0,
                }),
                Err(_) => Sent::Unknown {
                    reason: "the conversation ended during the turn".into(),
                },
            }
        })
    }

    /// The journal of the session knows. [`Postman::before`] asks it.
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

impl From<Due> for Request {
    fn from(due: Due) -> Self {
        Self::Due { due }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pieria::reports::tests::postman;

    fn promise() -> Promised {
        Promised {
            promise: "p".into(),
            agent: "core".into(),
            due_ms: 1,
            text: "I'll check the build".into(),
            session: Some("one".into()),
            origin: None,
            notify: true,
            spoken: true,
            kind: psys_behavior::promise::Kind::Action,
        }
    }

    /// Claim the turn in `postman` and say whether nobody reads there any more.
    async fn claim(postman: &Arc<Postman>) -> bool {
        assert!(matches!(
            postman.before(&promise()).await.unwrap(),
            Before::Free
        ));
        let gone = Arc::new(AtomicBool::new(false));
        let starter = Starter {
            postman: postman.clone(),
            promise: "p".into(),
            told: Mutex::default(),
            gone: gone.clone(),
            declined: postman.turns.declined.clone(),
        };
        let mut channels = Channels::default();
        channels.add_sender(Arc::new(starter)).unwrap();
        let id = Mail::id("p");
        let sent = channels
            .deliver(&postman.mail.store, &id, &|| Wall.now())
            .await;
        assert!(matches!(sent.unwrap().state, State::Failed { .. }));
        gone.load(Ordering::Relaxed)
    }

    #[tokio::test]
    async fn a_client_that_takes_no_turns_still_gets_reports_and_leaves_the_work() {
        let dir = tempfile::tempdir().unwrap();
        let (one, seen) = postman(dir.path(), "one");
        assert!(one.takes(&promise()));
        let client = std::thread::spawn(move || {
            assert!(matches!(seen.recv().unwrap(), Input::Due(_)));
            seen
        });
        // It reads on, so the other contacts must go on as well.
        assert!(!claim(&one).await);
        assert!(!one.takes(&promise()));

        // Nothing began, so another conversation is free to start it.
        drop(client.join().unwrap());
        let (two, seen) = postman(dir.path(), "two");
        assert!(two.takes(&promise()));
        drop(seen);
        assert!(claim(&two).await);
    }
}
