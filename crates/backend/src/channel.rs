// SPDX-License-Identifier: AGPL-3.0-only
//! One contract for messengers and mail. A channel turns its provider's calls
//! into these shapes. Which channels exist, what is said and when belong to the
//! product.
use crate::{
    Error, again,
    delivery::{Deliveries, Delivery, Found, Sent, State},
    named,
    store::{Change, Store, list, read},
};
use psys_outlets::BoxFuture;
use psys_types::At;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Where a message belongs. The provider's own names, as text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// The name under which the channel is registered.
    pub channel: String,
    /// A chat, a room or a mail address.
    pub room: String,
    /// A thread or topic inside the room. An answer without it lands elsewhere.
    pub topic: Option<String>,
}

/// A reference to a file. The ledgers never hold its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    /// What the channel or the product opens it by, such as a provider's file ID
    /// or the digest of a stored file.
    pub handle: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    /// The provider's ID, which the channel has checked. A shown name proves nothing.
    pub id: String,
    pub name: String,
    pub automated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inbound {
    /// The same for every repeat of one message. Unique within its channel.
    pub id: String,
    pub place: Place,
    pub author: Author,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub reply_to: Option<String>,
    pub sent_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outbound {
    pub place: Place,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub reply_to: Option<String>,
    /// Ask for no sound where the channel can do that.
    pub silent: bool,
}

impl Outbound {
    #[must_use]
    pub fn text(place: Place, text: impl Into<String>) -> Self {
        Self {
            place,
            text: text.into(),
            attachments: Vec::new(),
            reply_to: None,
            silent: false,
        }
    }
}

/// Messages after a cursor, and the cursor after them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub messages: Vec<Inbound>,
    pub cursor: Option<String>,
}

/// The outward half of a channel.
pub trait Sends: Send + Sync {
    fn name(&self) -> &str;
    /// Try once. Pass `id` on where the provider takes a key against duplicates.
    /// Answer [`Sent::Unknown`] unless it is certain what happened.
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent>;
    /// Find out whether an earlier attempt arrived. Many providers cannot tell,
    /// and then [`Found::Unknown`] is the right answer.
    fn look_up<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Found>;
}

/// The inward half of a channel.
pub trait Receives: Send + Sync {
    fn name(&self) -> &str;
    fn receive<'a>(&'a self, cursor: Option<&'a str>) -> BoxFuture<'a, Result<Batch, String>>;
}

/// Whether to take a message in. One that is left out is saved nowhere.
pub type Filter = Box<dyn Fn(&Inbound) -> bool + Send + Sync>;

const CURSORS: &str = "channel/cursor/";
const WAITING: &str = "channel/waiting/";
const SEEN: &str = "channel/seen/";

/// The channels a product registered, and its filters.
#[derive(Default)]
pub struct Channels {
    senders: BTreeMap<String, Arc<dyn Sends>>,
    receivers: BTreeMap<String, Arc<dyn Receives>>,
    filters: Vec<Filter>,
}

/// Channel names become part of keys, so they hold no separator.
fn channel_name(name: &str) -> Result<(), Error> {
    named(name)?;
    if name.contains('/') {
        return Err(Error::Invalid("a channel name holds no slash"));
    }
    Ok(())
}

impl Channels {
    /// # Errors
    /// Refuses a name that is taken or unusable.
    pub fn add_sender(&mut self, sender: Arc<dyn Sends>) -> Result<(), Error> {
        let name = sender.name().to_owned();
        channel_name(&name)?;
        if self.senders.contains_key(&name) {
            return Err(Error::Invalid("this channel name is taken"));
        }
        self.senders.insert(name, sender);
        Ok(())
    }

    /// # Errors
    /// Refuses a name that is taken or unusable.
    pub fn add_receiver(&mut self, receiver: Arc<dyn Receives>) -> Result<(), Error> {
        let name = receiver.name().to_owned();
        channel_name(&name)?;
        if self.receivers.contains_key(&name) {
            return Err(Error::Invalid("this channel name is taken"));
        }
        self.receivers.insert(name, receiver);
        Ok(())
    }

    /// Every filter has to agree before a message is taken in.
    pub fn add_filter(&mut self, filter: impl Fn(&Inbound) -> bool + Send + Sync + 'static) {
        self.filters.push(Box::new(filter));
    }

    /// Ask one channel for what is new and take it in.
    ///
    /// # Errors
    /// Fails if the channel or the store does. Nothing is lost: the cursor stays.
    /// It also stays if another pull moved it meanwhile, so no late reply sets it back.
    pub async fn pull(&self, store: &dyn Store, channel: &str, now: At) -> Result<usize, Error> {
        let receiver = self
            .receivers
            .get(channel)
            .ok_or_else(|| Error::NoChannel(channel.into()))?;
        let cursor = read::<String>(store, &format!("{CURSORS}{channel}")).await?;
        let (from, cursor) = cursor.map_or((0, None), |(version, cursor)| (version, Some(cursor)));
        let batch = receiver
            .receive(cursor.as_deref())
            .await
            .map_err(Error::Channel)?;
        again!(self.accept_once(store, channel, &batch, Some(from), now))
    }

    /// Take in messages that a provider pushed or [`Self::pull`] fetched. They
    /// are saved in one commit with the cursor, each once however often it comes.
    ///
    /// # Errors
    /// Refuses a message that names another channel. Fails if the store does.
    pub async fn accept(
        &self,
        store: &dyn Store,
        channel: &str,
        batch: &Batch,
        now: At,
    ) -> Result<usize, Error> {
        channel_name(channel)?;
        again!(self.accept_once(store, channel, batch, None, now))
    }

    /// `from` is the version of the cursor that the batch was fetched with.
    async fn accept_once(
        &self,
        store: &dyn Store,
        channel: &str,
        batch: &Batch,
        from: Option<u64>,
        now: At,
    ) -> Result<usize, Error> {
        let (mut changes, mut ids, mut taken) = (Vec::new(), BTreeSet::new(), 0);
        for message in &batch.messages {
            named(&message.id)?;
            if message.place.channel != channel {
                return Err(Error::Invalid("a message names another channel"));
            }
            if !ids.insert(&message.id) || !self.filters.iter().all(|keep| keep(message)) {
                continue;
            }
            let id = format!("{channel}/{}", message.id);
            if store.get(&format!("{SEEN}{id}")).await?.is_some() {
                continue;
            }
            changes.push(Change::put(format!("{SEEN}{id}"), 0, &now.0)?);
            changes.push(Change::put(format!("{WAITING}{id}"), 0, message)?);
            taken += 1;
        }
        if let Some(cursor) = &batch.cursor {
            let key = format!("{CURSORS}{channel}");
            let old = read::<String>(store, &key).await?;
            let version = old.as_ref().map_or(0, |(version, _)| *version);
            let moved = from.is_some_and(|from| from != version);
            if !moved && old.is_none_or(|(_, old)| old != *cursor) {
                changes.push(Change::put(key, version, cursor)?);
            }
        }
        if !changes.is_empty() {
            store.commit(changes).await?;
        }
        Ok(taken)
    }

    /// Send one delivery from the ledger, once.
    ///
    /// If an earlier attempt may have arrived, this looks for it first. It sends
    /// again only when the channel is certain that it did not. Otherwise the
    /// delivery stays [`State::Unknown`]. Dropping this future midway leaves the
    /// delivery in flight, which [`Deliveries::recover`] turns into unknown.
    ///
    /// # Errors
    /// Fails if the delivery cannot be sent now, or the store fails.
    pub async fn deliver(&self, store: &dyn Store, id: &str, now: At) -> Result<Delivery, Error> {
        let ledger = Deliveries::new(store);
        let mut delivery = ledger.get(id).await?.ok_or(Error::NoSuch)?;
        let Some(message) = delivery.message.clone() else {
            return Ok(delivery);
        };
        let name = &message.place.channel;
        let sender = self
            .senders
            .get(name)
            .ok_or_else(|| Error::NoChannel(name.clone()))?;
        if matches!(delivery.state, State::Unknown { .. }) {
            let found = sender.look_up(id, &message).await;
            delivery = ledger.resolve(id, delivery.attempts, found, now).await?;
            if delivery.state != State::Pending {
                return Ok(delivery);
            }
        }
        let attempt = ledger.claim(id, now).await?;
        let sent = sender.send(id, &attempt.message).await;
        ledger.settle(id, attempt.number, sent, now).await
    }
}

/// Messages that the product has not dealt with yet, by channel and ID.
///
/// # Errors
/// Fails if the store cannot be read.
pub async fn waiting(store: &dyn Store) -> Result<Vec<Inbound>, Error> {
    let found = list(store, WAITING).await?;
    Ok(found.into_iter().map(|(.., message)| message).collect())
}

/// The product has taken this message over. Its content leaves the store, and its
/// ID stays so that a repeat is still recognized. Saying so again is harmless.
///
/// # Errors
/// Fails if the store does.
pub async fn handled(store: &dyn Store, channel: &str, id: &str) -> Result<(), Error> {
    let key = format!("{WAITING}{channel}/{id}");
    let once = async || match store.get(&key).await? {
        Some(row) => {
            store
                .commit(vec![Change::remove(key.clone(), row.version)])
                .await
        }
        None => Ok(()),
    };
    again!(once())
}

/// Drop the IDs of handled messages that came before `before`. A provider that
/// still repeats one of them would bring it back.
///
/// # Errors
/// Fails if the store does.
pub async fn forget(store: &dyn Store, before: At) -> Result<(), Error> {
    let once = async || {
        let open: BTreeSet<_> = store
            .scan(WAITING)
            .await?
            .into_iter()
            .filter_map(|(key, _)| key.strip_prefix(WAITING).map(str::to_owned))
            .collect();
        let seen = list::<u64>(store, SEEN).await?.into_iter();
        let old = seen.filter(|(key, _, at)| {
            *at < before.0 && !key.strip_prefix(SEEN).is_some_and(|id| open.contains(id))
        });
        let changes: Vec<_> = old
            .map(|(key, version, _)| Change::remove(key, version))
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        store.commit(changes).await
    };
    again!(once())
}
