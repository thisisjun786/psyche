// SPDX-License-Identifier: AGPL-3.0-only
//! Promised reports that this gateway brings to a chat, whether or not the
//! conversation that promised them is still open.
//!
//! The ledger has each attempt before it goes out and its receipt after. The room
//! learns the result only then, and until it has, the chat holds back what the
//! person writes next. An answer to the report therefore meets an agent that
//! knows about it. Telegram cannot say whether a message arrived, so an attempt
//! with an unclear end is never repeated. The agent mentions it instead.
//!
//! Promised work is different. Its chat opens, and the agent there does it in a
//! turn.
use super::{
    Chats, Gateway,
    channel::{Channel, NAME},
    chat::{self, Inbound},
    route::Scope,
    text,
};
use crate::{
    live::Wall,
    pieria::{
        host::Desk,
        reports::{Mail, Taken},
    },
    program::Failure,
};
use psys_backend::{
    channel::{Channels, Outbound, Place, Sends},
    clock::Clock,
    delivery::{Deliveries, Delivery, Found, Sent, State},
};
use psys_behavior::{
    contacts::{Outcome, Promised, Promises},
    host::Store,
    promise::Kind,
};
use psys_kit::exclusions::Exclusions;
use psys_model::Clock as _;
use psys_outlets::BoxFuture;
use psys_session_journal::Sessions;
use psys_types::{Owner, SessionKey};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

/// How often to look for a new promise or another home chat.
const LOOK: Duration = Duration::from_secs(1);
/// Look at everything this often, even if nothing seems to have changed.
const SWEEP_MS: u64 = 5 * 60_000;
/// Wait this long after the records could not be read or written.
const TROUBLE_MS: u64 = 15_000;
/// Look this often whether a terminal has closed, which leaves its work to the home
/// chat.
const CLOSED_MS: u64 = 2_000;
/// Open the chat again after this long if the work in it has not ended.
const WORK_MS: u64 = 60_000;
/// Telegram takes this many UTF-16 units.
const LONGEST: usize = 4096;

pub struct Courier {
    gateway: Arc<Gateway>,
    chats: Arc<Mutex<Chats>>,
    owner: Owner,
    mail: Mail,
}

/// What one look at a report led to.
enum Next {
    /// The room has the result.
    Recorded,
    /// Look again then.
    At(u64),
    /// There is no chat to send it to.
    Nowhere,
}

enum Attempt {
    Ended(Outcome, Scope),
    /// A conversation with this session showed it before the room knew.
    Shown(String),
    /// This delivery was withdrawn so that another one takes its place.
    Replaced,
    Later(u64),
}

/// The current words, which the ledger never holds.
struct Saying {
    channel: Channel,
    words: String,
}

impl Sends for Saying {
    fn name(&self) -> &str {
        self.channel.name()
    }

    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let text = self.words.clone();
            let message = Outbound {
                text,
                ..message.clone()
            };
            self.channel.send(id, &message).await
        })
    }

    fn look_up<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Found> {
        self.channel.look_up(id, message)
    }
}

fn words(promise: &Promised) -> String {
    let whole = format!("Report from {}: {}", promise.agent, promise.text);
    if text::units(&whole) <= LONGEST {
        return whole;
    }
    format!("{}…", text::start_of(&whole, LONGEST - 1))
}

fn scope(place: &Place) -> Option<Scope> {
    let chat: i64 = place.room.parse().ok()?;
    Some(match &place.topic {
        Some(topic) => Scope::Topic(chat, topic.parse().ok()?),
        None if chat > 0 => Scope::Private(chat),
        None => Scope::Group(chat),
    })
}

/// When to try again. Telegram says how long to wait, and a longer outage is not
/// worth a try every second.
fn again(delivery: &Delivery, retry_ms: u64) -> u64 {
    let pause = 1000 << delivery.attempts.clamp(1, 6).saturating_sub(1);
    retry_ms.max(delivery.changed_ms.saturating_add(pause))
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Courier {
    pub fn new(gateway: Arc<Gateway>, chats: Arc<Mutex<Chats>>, owner: Owner) -> Self {
        Self {
            mail: Mail::at(&gateway.sessions, &owner),
            gateway,
            chats,
            owner,
        }
    }

    fn trouble(&self, cause: &str) {
        let line = format!("promised reports wait: {cause}. Trying again");
        self.gateway.bot.log(&line);
    }

    /// Record what the last run of this gateway left open. Call it once before
    /// the first message is read, because that message may answer a report.
    pub async fn settle(&self) {
        if self.mail.store.stamp().is_none() {
            return;
        }
        let result = async {
            let ledger = Deliveries::new(&self.mail.store);
            for delivery in ledger.open().await.map_err(failed)? {
                let ours = delivery.message.as_ref().map(|m| m.place.channel.as_str());
                if delivery.state == State::Dispatching && ours == Some(NAME) {
                    let reason = "the gateway ended during the attempt".into();
                    let lost = Sent::Unknown { reason };
                    let (id, number) = (&delivery.id, delivery.attempts);
                    let settled = ledger.settle(id, number, lost, Wall.now()).await;
                    settled.map_err(failed)?;
                }
            }
            self.pass(false).await
        };
        if let Err(cause) = result.await {
            self.trouble(&cause);
        }
    }

    /// Bring every report to its chat when it is due, until `stop` changes. A
    /// report that is on its way then still gets its receipt.
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        let (mut seen, mut next, mut told) = (None, 0, String::new());
        let mut waits = false;
        loop {
            let now = Wall.now().0;
            let found = (self.mail.store.stamp(), self.gateway.state().home());
            let changed = !waits && seen != Some(found);
            if found.0.is_some() && (changed || now >= next) {
                seen = Some(found);
                match self.pass(true).await {
                    Ok(wake) => {
                        next = wake;
                        waits = false;
                        told.clear();
                    }
                    Err(cause) => {
                        next = now + TROUBLE_MS;
                        waits = true;
                        if cause != told {
                            self.trouble(&cause);
                        }
                        told = cause;
                    }
                }
            }
            tokio::select! {
                _ = stop.wait_for(|stop| *stop) => return,
                () = tokio::time::sleep(LOOK) => {}
            }
        }
    }

    /// The room of the person and the sessions, opened only while there is
    /// something to do.
    async fn book(&self) -> Result<(Promises, Sessions), String> {
        let setting = std::env::var_os(crate::database::SETTING);
        let sessions = &self.gateway.sessions;
        let selected =
            crate::seat::select_for_chat(sessions, setting.as_deref(), &mut Vec::new()).await;
        let selected = selected.map_err(|Failure(_, cause)| cause)?;
        let rules = Exclusions::open_with_log(sessions, &self.owner, selected.policy)?;
        let book = Promises::new(
            Store::new(selected.seat),
            Arc::new(Desk(rules)),
            &self.owner,
        );
        book.start().await?;
        Ok((book, selected.db))
    }

    /// Deal with everything that is due. `send` is false before the first contact
    /// with Telegram. Returns when to look again.
    async fn pass(&self, send: bool) -> Result<u64, String> {
        let (clock, now) = (Clock::new(&self.mail.store), Wall.now());
        if send {
            clock.poll(now).await.map_err(failed)?;
        }
        let mut next = now.0 + SWEEP_MS;
        let fires = clock.unfinished().await.map_err(failed)?;
        if !fires.is_empty() {
            let (book, db) = self.book().await?;
            for fire in fires {
                // Someone can have called it off while an earlier one was sent.
                let open = book.open().await?;
                let promise = open.iter().find(|p| Mail::id(&p.promise) == fire.schedule);
                let over = match promise {
                    Some(promise) if promise.kind == Kind::Action => {
                        if let Some(at) = self.work(&db, promise, send) {
                            next = next.min(at);
                        }
                        false
                    }
                    Some(promise) => match self.report(&book, promise, send).await? {
                        Next::Recorded => true,
                        Next::At(at) => {
                            next = next.min(at);
                            false
                        }
                        // A new home chat brings us back.
                        Next::Nowhere => false,
                    },
                    None => {
                        self.withdraw(&fire.schedule).await?;
                        true
                    }
                };
                if over {
                    clock.finish(&fire.id).await.map_err(failed)?;
                }
            }
            let open = book.open().await?;
            self.mail.plan(&open).await.map_err(failed)?;
        }
        let wake = clock.next_wake().await.map_err(failed)?;
        Ok(wake.map_or(next, |at| next.min(at.0)))
    }

    /// Open the chat in which the agent does this work. It starts the turn itself,
    /// like any open conversation. Returns when to look again, or nothing if no chat
    /// is there for it.
    fn work(&self, db: &Sessions, promise: &Promised, send: bool) -> Option<u64> {
        let scope = match &promise.origin {
            Some(origin) => Scope::named(origin),
            None => self.gateway.state().home(),
        }?;
        let now = Wall.now().0;
        if !send {
            return Some(now);
        }
        let made = promise
            .session
            .as_ref()
            .filter(|_| promise.origin.is_none());
        let open = made.is_some_and(|name| {
            let (owner, name) = (self.owner.clone(), name.clone());
            db.held(&SessionKey { owner, name }).unwrap_or(false)
        });
        if open {
            return Some(now + CLOSED_MS);
        }
        super::lock(&self.chats).deliver(scope, None, Inbound::Open);
        Some(now + WORK_MS)
    }

    /// Nobody waits for this report any more, and the room knows its end.
    async fn withdraw(&self, id: &str) -> Result<(), String> {
        let ledger = Deliveries::new(&self.mail.store);
        for id in [id.to_owned(), Mail::home_id(id)] {
            if ledger.get(&id).await.map_err(failed)?.is_some() {
                // If it has ended, that stands. If nobody knows, it ends here.
                let _ = ledger.cancel(&id, Wall.now()).await;
                let _ = ledger.give_up(&id, Wall.now()).await;
            }
        }
        Ok(())
    }

    async fn report(
        &self,
        book: &Promises,
        promise: &Promised,
        send: bool,
    ) -> Result<Next, String> {
        let origin = promise.origin.as_deref().and_then(Scope::named);
        let home = self.gateway.state().home();
        let Some(first) = origin.or(home) else {
            return Ok(Next::Nowhere);
        };
        let id = Mail::id(&promise.promise);
        if self.mail.reached_home(&id).await.map_err(failed)? {
            let (route, _) = chat::route(&self.gateway, home.unwrap_or(first));
            let (name, session) = (&promise.promise, Some(&*route.session));
            book.reported(name, session, Outcome::Arrived).await?;
            return Ok(Next::Recorded);
        }
        let second = home.map(|home| (Mail::home_id(&id), home));
        let mut failed_at = None;
        for (id, scope) in [(id, first)].into_iter().chain(second) {
            if failed_at == Some(scope) {
                continue;
            }
            // Dropped once the room has the result, which lets the chat go on.
            let (_hold, held) = oneshot::channel();
            match self.attempt(&id, scope, promise, held, send).await? {
                Attempt::Later(at) => return Ok(Next::At(at)),
                Attempt::Replaced => {}
                Attempt::Shown(session) => {
                    let (name, outcome) = (&promise.promise, Outcome::Arrived);
                    book.reported(name, Some(&session), outcome).await?;
                    return Ok(Next::Recorded);
                }
                Attempt::Ended(Outcome::Failed, scope) => failed_at = Some(scope),
                Attempt::Ended(outcome, scope) => {
                    let (route, _) = chat::route(&self.gateway, scope);
                    let name = &promise.promise;
                    book.reported(name, Some(&route.session), outcome).await?;
                    if outcome == Outcome::Unsure {
                        self.withdraw(&Mail::id(name)).await?;
                    }
                    return Ok(Next::Recorded);
                }
            }
        }
        // The agent says so where it was promised.
        let session = match origin {
            Some(scope) => Some(chat::route(&self.gateway, scope).0.session),
            None => promise.session.clone(),
        };
        let name = &promise.promise;
        book.reported(name, session.as_deref(), Outcome::Failed)
            .await?;
        Ok(Next::Recorded)
    }

    async fn attempt(
        &self,
        id: &str,
        target: Scope,
        promise: &Promised,
        held: oneshot::Receiver<Vec<chat::Job>>,
        send: bool,
    ) -> Result<Attempt, String> {
        let (ledger, now) = (Deliveries::new(&self.mail.store), Wall.now());
        let delivery = match ledger.get(id).await.map_err(failed)? {
            Some(_) => ledger.caught_up(id, now).await.map_err(failed)?,
            None if !send => return Ok(Attempt::Later(now.0)),
            None => {
                let mut letter = Mail::letter(target.address());
                letter.silent = !promise.notify;
                ledger.enqueue(id, &letter, now).await.map_err(failed)?
            }
        };
        if let Some(message) = &delivery.message
            && message.place.channel != NAME
        {
            let taken = self.mail.take_over(&delivery, now).await;
            return Ok(match taken.map_err(failed)? {
                Taken::Shown(session) => Attempt::Shown(session),
                Taken::Free => Attempt::Replaced,
                Taken::Later(at) => Attempt::Later(at),
            });
        }
        let delivery = if delivery.state == State::Dispatching {
            // Only this courier sends these, one at a time, so an earlier look lost
            // the end of this one: its record could not be written.
            ledger.cut_off(id, now).await.map_err(failed)?;
            ledger.caught_up(id, now).await.map_err(failed)?
        } else {
            delivery
        };
        // The home chat can have changed since.
        let place = delivery.message.as_ref().map(|m| &m.place);
        let target = place.and_then(scope).unwrap_or(target);
        let due = match &delivery.state {
            State::Planned => now.0,
            State::Failed {
                retry_ms: Some(at), ..
            } => again(&delivery, *at),
            _ => now.0,
        };
        let waiting = matches!(
            delivery.state,
            State::Planned
                | State::Failed {
                    retry_ms: Some(_),
                    ..
                }
        );
        if waiting && (!send || due > now.0) {
            return Ok(Attempt::Later(due));
        }
        let delivery = if waiting {
            let hold = Inbound::Hold(held);
            super::lock(&self.chats).deliver(target, None, hold);
            let mut channels = Channels::default();
            let saying = Saying {
                channel: Channel(self.gateway.bot.clone()),
                words: words(promise),
            };
            channels.add_sender(Arc::new(saying)).map_err(failed)?;
            let sent = channels.deliver(&self.mail.store, id, &|| Wall.now()).await;
            sent.map_err(failed)?
        } else {
            delivery
        };
        Ok(match &delivery.state {
            // Telegram numbers its messages. A screen names its session.
            State::Delivered(receipt) if receipt.message.parse::<i64>().is_err() => {
                Attempt::Shown(receipt.message.clone())
            }
            State::Delivered(_) => Attempt::Ended(Outcome::Arrived, target),
            State::Uncertain { .. } => Attempt::Ended(Outcome::Unsure, target),
            State::Failed {
                reason,
                retry_ms: None,
            } => {
                let line = format!("a promised report was refused: {reason}");
                self.gateway.bot.log(&line);
                Attempt::Ended(Outcome::Failed, target)
            }
            State::Failed {
                retry_ms: Some(at), ..
            } => Attempt::Later(again(&delivery, *at)),
            State::Cancelled | State::Altered { .. } => Attempt::Replaced,
            State::Planned | State::Dispatching => Attempt::Later(now.0 + 1_000),
        })
    }
}
