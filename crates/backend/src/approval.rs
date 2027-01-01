// SPDX-License-Identifier: AGPL-3.0-only
//! Carries a question about one exact act to a person's screens and one answer
//! back.
//!
//! The relay decides nothing. A core asks only after its own gate returned
//! [`Decision::Ask`], and an answer leaves here as
//! an [`Answer`] that the same gate checks against the act it is about to run. An
//! answer to other content, or none at all, therefore allows nothing.
use crate::Error;
use hmac::{Hmac, KeyInit, Mac};
use psys_outlets::rows::{Change, RowError, RowStore as Store, again, list, read, sha256};
/// What the core's gate gives and takes.
pub use psys_permission::{Answer, Decision};
use psys_types::{Act, At, Call, Kind, Owner, RunId, SessionKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{Mutex, broadcast};

const CARDS: &str = "approval/card/";
const OPEN: &str = "approval/open/";
/// A surface that falls further behind has to subscribe again.
const BACKLOG: usize = 256;

/// One exact act that waits for a person, as a worker or the hub sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub product: String,
    pub person: String,
    pub agent: String,
    pub session: String,
    pub run: u64,
    pub act_id: u64,
    pub revision: u64,
    pub kind: ActKind,
    pub tool: String,
    /// The exact arguments. A screen that shows less must say so.
    pub args: String,
    /// The product's words for the act.
    pub summary: String,
    pub reversible: bool,
    pub expires_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActKind {
    Read,
    Outward,
    Child,
}

impl Question {
    #[must_use]
    pub fn new(
        who: &SessionKey,
        run: RunId,
        call: &Call,
        summary: &str,
        reversible: bool,
        expires: At,
    ) -> Self {
        Self {
            product: who.owner.product().into(),
            person: who.owner.person().into(),
            agent: who.owner.agent().into(),
            session: who.name.clone(),
            run: run.0,
            act_id: call.act.id,
            revision: call.act.rev,
            kind: match call.act.kind {
                Kind::Read => ActKind::Read,
                Kind::Outward => ActKind::Outward,
                Kind::Child => ActKind::Child,
            },
            tool: call.tool.clone(),
            args: call.args.clone(),
            summary: summary.into(),
            reversible,
            expires_ms: expires.0,
        }
    }

    /// The same for every revision of one act.
    #[must_use]
    pub fn card_id(&self) -> String {
        hash(&(
            (&self.product, &self.person, &self.agent),
            (&self.session, self.run, self.act_id),
        ))
    }

    /// SHA-256 of everything a person can see of the act. The expiry is left out.
    #[must_use]
    pub fn seal(&self) -> String {
        hash(&Self {
            expires_ms: 0,
            ..self.clone()
        })
    }

    fn who(&self) -> Option<SessionKey> {
        Some(SessionKey {
            owner: Owner::new(&self.product, &self.person, &self.agent)?,
            name: self.session.clone(),
        })
    }

    fn call(&self) -> Call {
        Call {
            act: Act {
                id: self.act_id,
                rev: self.revision,
                kind: match self.kind {
                    ActKind::Read => Kind::Read,
                    ActKind::Outward => Kind::Outward,
                    ActKind::Child => Kind::Child,
                },
            },
            tool: self.tool.clone(),
            args: self.args.clone(),
        }
    }
}

/// These values hold text and numbers only, which always serialize.
fn text(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

fn hash(value: &impl Serialize) -> String {
    sha256(&text(value))
}

/// How a question ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Allowed,
    Denied,
    /// Nobody answered in time. The act still waits, and the core may ask again.
    Expired,
    /// The core stopped the act or took the approval back.
    Withdrawn,
    /// The act changed, so the core asked about its new revision.
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub seal: String,
    pub question: Question,
    /// `None` while the question is open.
    pub ending: Option<Ending>,
    /// The person and the surface that answered.
    pub answered_by: Option<(String, String)>,
    pub changed_ms: u64,
}

/// A person's answer from one surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vote {
    pub card: String,
    pub revision: u64,
    /// The seal of the card that was on the screen.
    pub seal: String,
    /// The expiry of the card that was on the screen. An answer to an expired
    /// question does not count when the same question is asked again.
    pub expires_ms: u64,
    pub allow: bool,
    pub surface: String,
    pub approver: String,
    /// What [`Approvers`] checks. Empty if the host authenticates the connection.
    #[serde(default)]
    pub proof: String,
}

type Signature = Hmac<Sha256>;

impl Vote {
    #[must_use]
    pub fn new(card: &Card, allow: bool, surface: &str, approver: &str) -> Self {
        Self {
            card: card.id.clone(),
            revision: card.question.revision,
            seal: card.seal.clone(),
            expires_ms: card.question.expires_ms,
            allow,
            surface: surface.into(),
            approver: approver.into(),
            proof: String::new(),
        }
    }

    fn signature(&self, key: &[u8]) -> Option<Signature> {
        let bare = Self {
            proof: String::new(),
            ..self.clone()
        };
        let signature = Signature::new_from_slice(key).ok()?;
        Some(signature.chain_update(text(&("psyche-approval-1", bare))))
    }

    /// Sign with the key that this surface shares with the hub.
    #[must_use]
    pub fn signed(mut self, key: &[u8]) -> Self {
        if let Some(signature) = self.signature(key) {
            let bytes = signature.finalize().into_bytes();
            self.proof = base16ct::lower::encode_string(&bytes);
        }
        self
    }
}

/// Who may answer. Accounts and sign-in belong to the host.
pub trait Approvers: Send + Sync {
    fn may(&self, vote: &Vote, question: &Question) -> bool;
}

/// One shared key for each surface. A surface answers only for its own person,
/// and only questions put to that person.
#[derive(Default)]
pub struct SurfaceKeys(BTreeMap<String, (String, Vec<u8>)>);

impl SurfaceKeys {
    /// # Errors
    /// Refuses a key below 32 bytes.
    pub fn add(&mut self, surface: &str, person: &str, key: Vec<u8>) -> Result<(), Error> {
        if key.len() < 32 {
            return Err(Error::Invalid("a surface key needs at least 32 bytes"));
        }
        self.0.insert(surface.into(), (person.into(), key));
        Ok(())
    }
}

impl Approvers for SurfaceKeys {
    fn may(&self, vote: &Vote, question: &Question) -> bool {
        let Some((person, key)) = self.0.get(&vote.surface) else {
            return false;
        };
        let (Some(signature), Ok(proof)) = (
            vote.signature(key),
            base16ct::lower::decode_vec(&vote.proof),
        ) else {
            return false;
        };
        *person == vote.approver
            && *person == question.person
            && signature.verify_slice(&proof).is_ok()
    }
}

/// What a surface shows or takes away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Asked(Box<Card>),
    /// Remove the card if it still shows this revision.
    Resolved {
        card: String,
        revision: u64,
        ending: Ending,
    },
}

/// A surface fell behind. Subscribe again for the questions that are open now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("this surface missed events: subscribe again")]
pub struct Missed;

/// The questions to one person: those open now, then each change. A change may
/// repeat what `cards` already shows.
pub struct Surface {
    pub cards: Vec<Card>,
    person: (String, String),
    events: broadcast::Receiver<News>,
}

type News = ((String, String), Event);

impl Surface {
    /// The next change, or `None` when the relay is gone.
    ///
    /// # Errors
    /// Fails if the surface fell too far behind.
    pub async fn next(&mut self) -> Result<Option<Event>, Missed> {
        loop {
            match self.events.recv().await {
                Ok((person, event)) if person == self.person => return Ok(Some(event)),
                Ok(_) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(None),
                Err(broadcast::error::RecvError::Lagged(_)) => return Err(Missed),
            }
        }
    }
}

/// The hub's side. Use one relay for a store, since only it tells the surfaces.
pub struct Relay {
    store: Arc<dyn Store>,
    approvers: Box<dyn Approvers>,
    events: broadcast::Sender<News>,
    /// Held from a commit until its events are out, so that surfaces hear of
    /// changes in the order in which they were saved.
    turn: Mutex<()>,
}

impl Relay {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, approvers: Box<dyn Approvers>) -> Self {
        Self {
            store,
            approvers,
            events: broadcast::Sender::new(BACKLOG),
            turn: Mutex::default(),
        }
    }

    fn tell(&self, question: &Question, event: Event) {
        let person = (question.product.clone(), question.person.clone());
        // Nobody may be watching. A surface that comes later reads the open cards.
        let _ = self.events.send((person, event));
    }

    fn resolved(&self, card: &Card, ending: Ending) {
        let event = Event::Resolved {
            card: card.id.clone(),
            revision: card.question.revision,
            ending,
        };
        self.tell(&card.question, event);
    }

    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn card(&self, id: &str) -> Result<Option<Card>, Error> {
        Ok(self.load(id).await?.map(|(_, card)| card))
    }

    async fn load(&self, id: &str) -> Result<Option<(u64, Card)>, Error> {
        Ok(read(self.store.as_ref(), &format!("{CARDS}{id}")).await?)
    }

    /// Save a card and keep the list of open ones in step.
    async fn save(&self, version: u64, was_open: bool, card: &Card) -> Result<(), Error> {
        let mut changes = vec![Change::put(format!("{CARDS}{}", card.id), version, card)?];
        let open = format!("{OPEN}{}", card.id);
        match (was_open, card.ending.is_none()) {
            (false, true) => changes.push(Change::put(open, 0, &())?),
            (true, false) => changes.push(Change::remove(open, 1)),
            _ => {}
        }
        Ok(self.store.commit(changes).await?)
    }

    /// Put a question to the person's surfaces. Asking the same again, for example
    /// after a lost connection, returns the card with its ending and shows nothing
    /// new. Only an expired question opens again. A newer revision replaces an
    /// older one, whatever had been decided about it.
    ///
    /// # Errors
    /// Refuses an older revision, and other content under the same revision.
    pub async fn ask(&self, question: &Question, now: At) -> Result<Card, Error> {
        if question.who().is_none() || question.expires_ms <= now.0 {
            return Err(Error::Invalid(
                "a question needs an owner and an expiry in the future",
            ));
        }
        again!(Error, self.ask_once(question, now))
    }

    async fn ask_once(&self, question: &Question, now: At) -> Result<Card, Error> {
        let card = Card {
            id: question.card_id(),
            seal: question.seal(),
            question: question.clone(),
            ending: None,
            answered_by: None,
            changed_ms: now.0,
        };
        let old = self.load(&card.id).await?;
        let version = old.as_ref().map_or(0, |(version, _)| *version);
        let old = old.map(|(_, old)| old);
        if let Some(old) = &old {
            let current = old.question.revision;
            if current > question.revision {
                return Err(Error::Stale { current });
            }
            if current == question.revision {
                if old.seal != card.seal {
                    return Err(Error::Changed);
                }
                let lapsed = match old.ending {
                    None => old.question.expires_ms <= now.0,
                    Some(ending) => ending == Ending::Expired,
                };
                if !lapsed {
                    return Ok(old.clone());
                }
            }
        }
        let open = old.filter(|old| old.ending.is_none());
        let _turn = self.turn.lock().await;
        self.save(version, open.is_some(), &card).await?;
        if let Some(old) = open.filter(|old| old.question.revision < question.revision) {
            self.resolved(&old, Ending::Superseded);
        }
        self.tell(question, Event::Asked(Box::new(card.clone())));
        Ok(card)
    }

    /// Take the first valid answer. Every other surface is told to drop the card.
    ///
    /// # Errors
    /// Refuses an approver who may not decide, a stale revision, content the
    /// person did not see, a late answer and every answer after the first.
    pub async fn decide(&self, vote: &Vote, now: At) -> Result<Card, Error> {
        again!(Error, self.decide_once(vote, now))
    }

    async fn decide_once(&self, vote: &Vote, now: At) -> Result<Card, Error> {
        let (version, mut card) = self.load(&vote.card).await?.ok_or(Error::NoSuch)?;
        if !self.approvers.may(vote, &card.question) {
            return Err(Error::Unauthorized);
        }
        let current = card.question.revision;
        if vote.revision != current {
            return Err(Error::Stale { current });
        }
        if vote.seal != card.seal {
            return Err(Error::Changed);
        }
        match card.ending {
            Some(Ending::Expired) => return Err(Error::Expired),
            Some(ending) => return Err(Error::AlreadyResolved(ending)),
            None => {}
        }
        if card.question.expires_ms <= now.0 {
            self.end(version, card, Ending::Expired, now).await?;
            return Err(Error::Expired);
        }
        if vote.expires_ms != card.question.expires_ms {
            return Err(Error::Expired);
        }
        card.answered_by = Some((vote.approver.clone(), vote.surface.clone()));
        let ending = if vote.allow {
            Ending::Allowed
        } else {
            Ending::Denied
        };
        self.end(version, card, ending, now).await
    }

    async fn end(
        &self,
        version: u64,
        mut card: Card,
        ending: Ending,
        now: At,
    ) -> Result<Card, Error> {
        let was_open = card.ending.is_none();
        card.ending = Some(ending);
        card.changed_ms = now.0;
        let _turn = self.turn.lock().await;
        self.save(version, was_open, &card).await?;
        self.resolved(&card, ending);
        Ok(card)
    }

    /// The core stopped the act or takes its approval back. An act that already
    /// started has to be stopped by the core itself.
    ///
    /// # Errors
    /// Fails if there is no such card or the store does.
    pub async fn withdraw(&self, id: &str, now: At) -> Result<(), Error> {
        let once = async || {
            let (version, card) = self.load(id).await?.ok_or(Error::NoSuch)?;
            if matches!(card.ending, None | Some(Ending::Allowed)) {
                self.end(version, card, Ending::Withdrawn, now).await?;
            }
            Ok(())
        };
        again!(Error, once())
    }

    /// End every question whose time has passed, and say when the next one does.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn expire(&self, now: At) -> Result<Option<At>, Error> {
        let mut next = None;
        for card in self.open_cards().await? {
            let once = async || {
                let Some((version, card)) = self.load(&card.id).await? else {
                    return Ok(None);
                };
                if card.ending.is_some() {
                    return Ok(None);
                }
                if card.question.expires_ms > now.0 {
                    return Ok(Some(card.question.expires_ms));
                }
                self.end(version, card, Ending::Expired, now).await?;
                Ok(None)
            };
            let later: Result<Option<u64>, Error> = again!(Error, once());
            next = next.into_iter().chain(later?).min();
        }
        Ok(next.map(At))
    }

    async fn open_cards(&self) -> Result<Vec<Card>, Error> {
        let mut cards = Vec::new();
        for (key, _) in self.store.scan(OPEN).await? {
            if let Some(id) = key.strip_prefix(OPEN) {
                cards.extend(self.card(id).await?.filter(|card| card.ending.is_none()));
            }
        }
        Ok(cards)
    }

    /// Show one person's questions on a surface. The host authenticates it first.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn subscribe(&self, product: &str, person: &str) -> Result<Surface, Error> {
        // First the changes and then the cards, so that nothing falls between.
        let events = self.events.subscribe();
        let mut cards = self.open_cards().await?;
        cards.retain(|card| card.question.product == product && card.question.person == person);
        Ok(Surface {
            cards,
            person: (product.into(), person.into()),
            events,
        })
    }

    /// The person's yes, for the core's gate. `None` in every other case. It names
    /// one exact act, so asking for it again gives no second permission.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn answer(&self, id: &str) -> Result<Option<Answer>, Error> {
        let card = self.card(id).await?;
        Ok(card
            .filter(|card| card.ending == Some(Ending::Allowed))
            .and_then(|card| {
                let who = card.question.who()?;
                let run = RunId(card.question.run);
                Some(Answer::new(&who, run, &card.question.call()))
            }))
    }

    /// Wait for the end of one revision. Only the caller waits. Call
    /// [`Self::expire`] on time, or a question nobody answers never ends.
    ///
    /// # Errors
    /// Fails if there is no such card or the store fails.
    pub async fn wait(&self, id: &str, revision: u64) -> Result<Ending, Error> {
        let mut events = self.events.subscribe();
        loop {
            let card = self.card(id).await?.ok_or(Error::NoSuch)?;
            if card.question.revision > revision {
                return Ok(Ending::Superseded);
            }
            if let Some(ending) = card.ending {
                return Ok(ending);
            }
            // A missed event is no harm, because the card is read again. This
            // relay holds a sender, so the queue cannot close.
            let _ = events.recv().await;
        }
    }

    /// Drop questions that ended before `before`. Keep them for as long as a core
    /// may still ask what came of one.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn forget(&self, before: At) -> Result<(), Error> {
        let once = async || {
            let cards = list::<Card>(self.store.as_ref(), CARDS).await?;
            let old = cards
                .into_iter()
                .filter(|(.., card)| card.ending.is_some() && card.changed_ms < before.0);
            let changes: Vec<_> = old
                .map(|(key, version, _)| Change::remove(key, version))
                .collect();
            if changes.is_empty() {
                return Ok(());
            }
            self.store.commit(changes).await
        };
        Ok(again!(RowError, once())?)
    }
}

/// After a restore: a yes counted for what the person knew then, so open questions
/// and given permissions go. Every other ending stays.
pub(crate) async fn settle_restored(store: &dyn Store) -> Result<(), Error> {
    let mut changes = Vec::new();
    for (key, row) in store.scan("approval/").await? {
        // An open question has a second row without a card.
        let over = serde_json::from_str::<Card>(&row.body)
            .is_ok_and(|card| !matches!(card.ending, None | Some(Ending::Allowed)));
        if !over {
            changes.push(Change::remove(key, row.version));
        }
    }
    Ok(store.commit(changes).await?)
}
