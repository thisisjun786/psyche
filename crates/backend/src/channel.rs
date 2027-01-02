// SPDX-License-Identifier: AGPL-3.0-only
//! Taking messages in once and sending each one once. The shapes come from
//! [`psys_channel`]. Which channels exist, what is said and when belong to the
//! product.
use crate::{
    Error,
    delivery::{Deliveries, Delivery, State},
};
pub use psys_channel::{
    Attachment, Author, Batch, Inbound, Outbound, Payload, Payloads, Place, Receives, Sends,
};
use psys_outlets::rows::{Change, RowError, RowStore as Store, again, clear, list, named, read};
use psys_types::At;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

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

fn register<T>(taken: &mut BTreeMap<String, T>, name: String, channel: T) -> Result<(), Error> {
    channel_name(&name)?;
    if taken.contains_key(&name) {
        return Err(Error::Invalid("this channel name is taken"));
    }
    taken.insert(name, channel);
    Ok(())
}

impl Channels {
    /// # Errors
    /// Refuses a name that is taken or unusable.
    pub fn add_sender(&mut self, sender: Arc<dyn Sends>) -> Result<(), Error> {
        register(&mut self.senders, sender.name().to_owned(), sender)
    }

    /// # Errors
    /// Refuses a name that is taken or unusable.
    pub fn add_receiver(&mut self, receiver: Arc<dyn Receives>) -> Result<(), Error> {
        register(&mut self.receivers, receiver.name().to_owned(), receiver)
    }

    /// Every filter has to agree before a message is taken in.
    pub fn add_filter(&mut self, filter: impl Fn(&Inbound) -> bool + Send + Sync + 'static) {
        self.filters.push(Box::new(filter));
    }

    /// Where to open the words of messages that only refer to them.
    pub fn set_payloads(&mut self, payloads: Arc<dyn Payloads>) {
        self.payloads = Some(payloads);
    }

    fn sender(&self, message: &Outbound) -> Result<&Arc<dyn Sends>, Error> {
        let name = &message.place.channel;
        let sender = self.senders.get(name);
        sender.ok_or_else(|| Error::NoChannel(name.clone()))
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
        again!(
            Error,
            self.accept_once(store, channel, &batch, Some(from), now)
        )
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
        again!(Error, self.accept_once(store, channel, batch, None, now))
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

    /// Find out how an earlier attempt ended, and send nothing. A delivery that the
    /// channel is certain it never got is [`State::Planned`] again.
    ///
    /// # Errors
    /// Fails if there is no such delivery or channel, or the store fails.
    pub async fn look(&self, store: &dyn Store, id: &str, now: At) -> Result<Delivery, Error> {
        let ledger = Deliveries::new(store);
        let delivery = ledger.caught_up(id, now).await?;
        let (State::Uncertain { .. }, Some(message)) = (&delivery.state, &delivery.message) else {
            return Ok(delivery);
        };
        let sender = self.sender(message)?;
        let words = self.words(message).await?;
        let known = match &words {
            Words::Ready(whole) => whole,
            Words::Withdrawn | Words::Altered => message,
        };
        let found = sender.look_up(id, known).await;
        ledger.resolve(id, delivery.attempts, found, now).await
    }

    /// Send one delivery from the ledger, once.
    ///
    /// If an earlier attempt may have arrived, this looks for it first. It sends
    /// again only when the channel is certain that it did not. An attempt counts
    /// also if only the store's ledger of attempts knows of it. Otherwise the
    /// delivery stays [`State::Uncertain`]. Words that were withdrawn end it as
    /// [`State::Cancelled`] and changed ones as [`State::Altered`], both unsent.
    /// Dropping this future midway leaves the delivery in flight, which
    /// [`Deliveries::recover`] turns into unknown.
    ///
    /// `clock` tells the time. It is asked again once the channel has answered, so a
    /// wait that the channel asks for starts then, however long the answer took.
    ///
    /// # Errors
    /// Fails if the delivery cannot be sent now, or the store fails.
    pub async fn deliver(
        &self,
        store: &dyn Store,
        id: &str,
        clock: &(dyn Fn() -> At + Sync),
    ) -> Result<Delivery, Error> {
        let ledger = Deliveries::new(store);
        let now = clock();
        let mut delivery = ledger.caught_up(id, now).await?;
        if matches!(delivery.state, State::Uncertain { .. }) {
            delivery = self.look(store, id, now).await?;
            if delivery.state != State::Planned {
                return Ok(delivery);
            }
        }
        let Some(message) = delivery.message.clone() else {
            return Ok(delivery);
        };
        let sender = self.sender(&message)?;
        // They can be withdrawn or changed while the channel looks.
        let now = clock();
        let message = match self.words(&message).await? {
            Words::Ready(message) => message,
            Words::Withdrawn => return ledger.cancel(id, now).await,
            Words::Altered => return ledger.altered(id, now).await,
        };
        let attempt = ledger.claim(id, now).await?;
        let sent = sender.send(id, &message).await;
        ledger.settle(id, attempt.number, sent, clock()).await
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
    Ok(clear(store, &format!("{WAITING}{channel}/{id}")).await?)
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
    Ok(again!(RowError, once())?)
}
