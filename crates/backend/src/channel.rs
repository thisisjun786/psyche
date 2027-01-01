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
use sha2::{Digest, Sha256};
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

/// Words that stay with the product. A ledger holds only where they are and
/// what they were, so withdrawing the original leaves no copy behind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    /// What [`Payloads`] opens the words by.
    pub handle: String,
    /// SHA-256 of the words, in lowercase hexadecimal digits.
    pub sha256: String,
}

impl Payload {
    /// Refer to `text`, which the product keeps under `handle`.
    #[must_use]
    pub fn of(handle: impl Into<String>, text: &str) -> Self {
        Self {
            handle: handle.into(),
            sha256: sha256(text.as_bytes()),
        }
    }

    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.sha256 == sha256(text.as_bytes())
    }
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

/// The product's own store of words.
pub trait Payloads: Send + Sync {
    /// The words behind a handle. `None` once they were withdrawn, which cancels
    /// the delivery. Answer an error while nobody can tell.
    fn open<'a>(&'a self, handle: &'a str) -> BoxFuture<'a, Result<Option<String>, String>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outbound {
    pub place: Place,
    /// Empty in the ledger if there is a `payload`. A channel gets the words.
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub reply_to: Option<String>,
    /// Ask for no sound where the channel can do that.
    pub silent: bool,
    /// One line above the message, for mail. The ledger holds it until the
    /// delivery ends, so it should say nothing that may be withdrawn.
    // Left out while unset. The digest of an earlier message has to stay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Keep the words out of the ledger. Then `text` has to be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Payload>,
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
            subject: None,
            payload: None,
        }
    }

    /// A message whose words stay with the product.
    #[must_use]
    pub fn referring(place: Place, payload: Payload) -> Self {
        Self {
            payload: Some(payload),
            ..Self::text(place, "")
        }
    }

    #[must_use]
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        if let Some(subject) = &self.subject
            && subject.contains(char::is_control)
        {
            return Err(Error::Invalid("a subject is one line"));
        }
        if let Some(payload) = &self.payload {
            named(&payload.handle)?;
            let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
            if payload.sha256.len() != 64 || !payload.sha256.bytes().all(hex) {
                return Err(Error::Invalid("a payload needs its SHA-256"));
            }
            if !self.text.is_empty() {
                return Err(Error::Invalid("a message has a text or a payload"));
            }
        }
        Ok(())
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
    /// and then [`Found::Unknown`] is the right answer. The words of a payload
    /// that is gone are missing here.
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
    payloads: Option<Arc<dyn Payloads>>,
}

/// A message as it can go out now.
enum Words {
    Ready(Box<Outbound>),
    Withdrawn,
    Altered,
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

    /// Where to open the words of messages that only refer to them.
    pub fn set_payloads(&mut self, payloads: Arc<dyn Payloads>) {
        self.payloads = Some(payloads);
    }

    async fn words(&self, message: &Outbound) -> Result<Words, Error> {
        let Some(payload) = &message.payload else {
            return Ok(Words::Ready(Box::new(message.clone())));
        };
        let store = self.payloads.as_ref();
        let store = store.ok_or(Error::Invalid("this message needs a store of payloads"))?;
        let text = store.open(&payload.handle).await.map_err(Error::Payload)?;
        Ok(match text {
            None => Words::Withdrawn,
            Some(text) if !payload.matches(&text) => Words::Altered,
            Some(text) => Words::Ready(Box::new(Outbound {
                text,
                ..message.clone()
            })),
        })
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
    /// delivery stays [`State::Unknown`]. Words that were withdrawn end it as
    /// [`State::Cancelled`] and changed ones as [`State::Altered`], both unsent.
    /// Dropping this future midway leaves the delivery in flight, which
    /// [`Deliveries::recover`] turns into unknown.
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
        let mut words = self.words(&message).await?;
        if matches!(delivery.state, State::Unknown { .. }) {
            let known = match &words {
                Words::Ready(whole) => whole,
                Words::Withdrawn | Words::Altered => &message,
            };
            let found = sender.look_up(id, known).await;
            delivery = ledger.resolve(id, delivery.attempts, found, now).await?;
            if delivery.state != State::Pending {
                return Ok(delivery);
            }
            // They can be withdrawn or changed while the channel looks.
            words = self.words(&message).await?;
        }
        let message = match words {
            Words::Ready(message) => message,
            Words::Withdrawn => return ledger.cancel(id, now).await,
            Words::Altered => return ledger.altered(id, now).await,
        };
        let attempt = ledger.claim(id, now).await?;
        let sent = sender.send(id, &message).await;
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
