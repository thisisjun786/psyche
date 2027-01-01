// SPDX-License-Identifier: AGPL-3.0-only
//! The ledger of everything sent outward.
//!
//! A delivery is recorded before it is sent and done only with the provider's
//! receipt. An attempt whose result is unknown is never repeated before someone
//! has looked for it ([0004](../../../docs/decisions/0004-check-before-retry.md)).
//!
//! # Keeping a product's journal in step
//!
//! There are two ways, and a crash at any point splits neither.
//!
//! - **One transaction.** Implement [`Store`] over the product's open database
//!   transaction and give it to [`Deliveries::new`]. The ledger and the journal
//!   then commit together. Send after that commit: an attempt has to be on
//!   disk first, so [`Deliveries::claim`] refuses an open transaction.
//! - **An inbox of receipts.** Choose the delivery ID in the journal first and
//!   [`Deliveries::enqueue`] it as often as needed. The end of a delivery is saved
//!   together with a notice in [`Deliveries::notices`]. Write the notice's key into
//!   the journal under a unique key, and only then call [`Deliveries::noted`].
//!   After a crash the same notice comes again, and the unique key drops it.
use crate::{Error, channel::Outbound};
use psys_outlets::rows::{Change, RowError, RowStore as Store, again, list, named, read, sha256};
use psys_types::At;
use serde::{Deserialize, Serialize};

const ITEMS: &str = "delivery/item/";
const OPEN: &str = "delivery/open/";
const NOTICES: &str = "delivery/notice/";

/// The provider's proof that a message arrived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// The provider's ID of the message.
    pub message: String,
    pub at_ms: u64,
}

/// The result of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Delivered(Receipt),
    /// It certainly did not arrive. `retry_after_ms` is `None` if trying again is useless.
    Refused {
        reason: String,
        retry_after_ms: Option<u64>,
    },
    /// The connection broke or the answer was unclear.
    Unknown {
        reason: String,
    },
}

/// What a look at the provider showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Delivered(Receipt),
    /// It certainly did not arrive, and no longer can.
    Absent,
    /// Something else stands there under this ID. The delivery ends, and nothing
    /// is sent over it.
    Altered,
    /// The provider cannot tell, or did not answer.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    InFlight,
    Confirmed(Receipt),
    /// `retry_ms` says from when it may be tried again. `None` is final.
    Failed {
        reason: String,
        retry_ms: Option<u64>,
    },
    Unknown {
        reason: String,
    },
    /// Withdrawn before it was sent, or before it was sent again.
    Cancelled,
    /// The messenger or the product holds other content than was recorded.
    Altered {
        reason: String,
    },
}

impl State {
    /// How a delivery that is over ended, with the word for its notice.
    fn end(&self) -> Option<(&'static str, Result<Receipt, String>)> {
        match self {
            Self::Confirmed(receipt) => Some(("confirmed", Ok(receipt.clone()))),
            Self::Failed {
                reason,
                retry_ms: None,
            } => Some(("failed", Err(reason.clone()))),
            Self::Cancelled => Some(("cancelled", Err("cancelled".into()))),
            Self::Altered { reason } => Some(("altered", Err(reason.clone()))),
            Self::Pending | Self::InFlight | Self::Failed { .. } | Self::Unknown { .. } => None,
        }
    }

    fn open(&self) -> bool {
        self.end().is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    /// The key against duplicates, chosen by the product.
    pub id: String,
    /// SHA-256 of the message, so that one ID cannot name two messages.
    pub digest: String,
    /// Gone once the delivery has ended.
    pub message: Option<Outbound>,
    pub state: State,
    pub attempts: u32,
    pub changed_ms: u64,
}

/// The right to send once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub number: u32,
    pub message: Outbound,
}

/// How a delivery ended, for the product's journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// Unique for each end. If proof arrives after a delivery was given up, the
    /// correction has another key than the failure.
    pub key: String,
    /// The delivery's ID.
    pub delivery: String,
    /// The receipt, or why the message will not arrive.
    pub end: Result<Receipt, String>,
}

fn digest(message: &Outbound) -> Result<String, Error> {
    let text = serde_json::to_vec(message).map_err(|_| Error::Invalid("unreadable message"))?;
    Ok(sha256(&text))
}

#[derive(Clone, Copy)]
pub struct Deliveries<'a> {
    store: &'a dyn Store,
}

impl<'a> Deliveries<'a> {
    #[must_use]
    pub fn new(store: &'a dyn Store) -> Self {
        Self { store }
    }

    /// Record a message before it is sent. The same ID with the same message
    /// returns the delivery that exists.
    ///
    /// # Errors
    /// Refuses an ID that already names another message, and a message that
    /// contradicts itself.
    pub async fn enqueue(&self, id: &str, message: &Outbound, now: At) -> Result<Delivery, Error> {
        named(id)?;
        message.check()?;
        let digest = digest(message)?;
        let once = async || {
            if let Some(old) = self.get(id).await? {
                return if old.digest == digest {
                    Ok(old)
                } else {
                    Err(Error::ReusedId)
                };
            }
            let delivery = Delivery {
                id: id.into(),
                digest: digest.clone(),
                message: Some(message.clone()),
                state: State::Pending,
                attempts: 0,
                changed_ms: now.0,
            };
            let changes = vec![
                Change::put(format!("{ITEMS}{id}"), 0, &delivery)?,
                Change::put(format!("{OPEN}{id}"), 0, &())?,
            ];
            self.store.commit(changes).await?;
            Ok(delivery)
        };
        again!(Error, once())
    }

    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn get(&self, id: &str) -> Result<Option<Delivery>, Error> {
        let found = read(self.store, &format!("{ITEMS}{id}")).await?;
        Ok(found.map(|(_, delivery)| delivery))
    }

    /// Every delivery that has not ended, by ID.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn open(&self) -> Result<Vec<Delivery>, Error> {
        let mut found = Vec::new();
        for (key, _) in self.store.scan(OPEN).await? {
            if let Some(id) = key.strip_prefix(OPEN) {
                found.extend(self.get(id).await?.filter(|d| d.state.open()));
            }
        }
        Ok(found)
    }

    /// Move one delivery on. `step` returns `None` to leave it as it is.
    async fn change(
        &self,
        id: &str,
        now: At,
        step: impl Fn(&Delivery) -> Result<Option<State>, Error>,
    ) -> Result<Delivery, Error> {
        let key = format!("{ITEMS}{id}");
        let once = async || {
            let Some((version, mut delivery)) = read::<Delivery>(self.store, &key).await? else {
                return Err(Error::NoSuch);
            };
            let Some(state) = step(&delivery)? else {
                return Ok(delivery);
            };
            let was_open = delivery.state.open();
            if state == State::InFlight {
                delivery.attempts += 1;
            }
            delivery.state = state;
            delivery.changed_ms = now.0;
            let mut changes = Vec::new();
            if let Some((ended, end)) = delivery.state.end() {
                delivery.message = None;
                if was_open {
                    changes.push(Change::remove(format!("{OPEN}{id}"), 1));
                }
                let notice = format!("{NOTICES}{id}");
                let old = self.store.get(&notice).await?.map_or(0, |row| row.version);
                let told = Notice {
                    key: format!("{id}#{ended}"),
                    delivery: id.to_owned(),
                    end,
                };
                changes.push(Change::put(notice, old, &told)?);
            }
            changes.push(Change::put(key.clone(), version, &delivery)?);
            self.store.commit(changes).await?;
            Ok(delivery)
        };
        again!(Error, once())
    }

    /// Take the right to send once. Only one caller gets it.
    ///
    /// # Errors
    /// [`Error::CheckFirst`] if an earlier attempt may have arrived, and
    /// [`Error::NotDurable`] inside a transaction that is still open.
    pub async fn claim(&self, id: &str, now: At) -> Result<Attempt, Error> {
        if !self.store.durable() {
            return Err(Error::NotDurable);
        }
        let delivery = self.change(id, now, |delivery| match &delivery.state {
            State::Pending => Ok(Some(State::InFlight)),
            State::Failed {
                retry_ms: Some(at), ..
            } if *at <= now.0 => Ok(Some(State::InFlight)),
            State::Failed {
                retry_ms: Some(at), ..
            } => Err(Error::NotYet(*at)),
            State::InFlight => Err(Error::InFlight),
            State::Unknown { .. } => Err(Error::CheckFirst),
            State::Confirmed(_)
            | State::Failed { .. }
            | State::Cancelled
            | State::Altered { .. } => Err(Error::Finished),
        });
        let delivery = delivery.await?;
        let message = delivery
            .message
            .ok_or_else(|| Error::Damaged(format!("{ITEMS}{id}")))?;
        Ok(Attempt {
            number: delivery.attempts,
            message,
        })
    }

    /// Record what came of an attempt.
    ///
    /// Proof of arrival counts from any attempt, however late, because it says
    /// that the message is there. The first receipt stays, and a receipt says
    /// nothing against [`State::Altered`]. Any other result counts only for the
    /// attempt that is under way.
    ///
    /// # Errors
    /// Fails if there is no such delivery or the store does.
    pub async fn settle(
        &self,
        id: &str,
        attempt: u32,
        sent: Sent,
        now: At,
    ) -> Result<Delivery, Error> {
        self.change(id, now, |delivery| {
            if attempt == 0 || attempt > delivery.attempts {
                return Err(Error::Invalid("there was no such attempt"));
            }
            let current = delivery.state == State::InFlight && delivery.attempts == attempt;
            Ok(match &sent {
                Sent::Delivered(_)
                    if matches!(delivery.state, State::Confirmed(_) | State::Altered { .. }) =>
                {
                    None
                }
                Sent::Delivered(receipt) => Some(State::Confirmed(receipt.clone())),
                _ if !current => None,
                Sent::Refused {
                    reason,
                    retry_after_ms,
                } => Some(State::Failed {
                    reason: reason.clone(),
                    retry_ms: retry_after_ms.map(|after| now.0.saturating_add(after)),
                }),
                Sent::Unknown { reason } => Some(State::Unknown {
                    reason: reason.clone(),
                }),
            })
        })
        .await
    }

    /// Record what a look at the provider showed about an unknown `attempt`.
    ///
    /// # Errors
    /// Fails if there is no such delivery or the store does.
    pub async fn resolve(
        &self,
        id: &str,
        attempt: u32,
        found: Found,
        now: At,
    ) -> Result<Delivery, Error> {
        match found {
            Found::Delivered(receipt) => {
                self.settle(id, attempt, Sent::Delivered(receipt), now)
                    .await
            }
            Found::Absent | Found::Altered => {
                let next = if found == Found::Absent {
                    State::Pending
                } else {
                    let reason = "the messenger holds other content under this ID".into();
                    State::Altered { reason }
                };
                self.change(id, now, |delivery| {
                    let same = delivery.attempts == attempt;
                    let unknown = matches!(delivery.state, State::Unknown { .. });
                    Ok((same && unknown).then(|| next.clone()))
                })
                .await
            }
            Found::Unknown => self.get(id).await?.ok_or(Error::NoSuch),
        }
    }

    /// Take back a delivery that is not on its way. Its words leave the ledger
    /// and it never goes out. The ID stays taken. Cancelling again is harmless.
    ///
    /// If an earlier attempt may have arrived and a receipt for it comes after
    /// all, the delivery becomes [`State::Confirmed`].
    ///
    /// # Errors
    /// [`Error::InFlight`] or [`Error::CheckFirst`] if the message may already be
    /// there, and [`Error::Finished`] after another end.
    pub async fn cancel(&self, id: &str, now: At) -> Result<Delivery, Error> {
        self.end_unsent(id, now, &State::Cancelled).await
    }

    /// The words behind a payload are not the ones that were recorded. The
    /// delivery ends unsent.
    ///
    /// # Errors
    /// As for [`Self::cancel`].
    pub async fn altered(&self, id: &str, now: At) -> Result<Delivery, Error> {
        let reason = "the payload is not the one that was recorded".into();
        self.end_unsent(id, now, &State::Altered { reason }).await
    }

    async fn end_unsent(&self, id: &str, now: At, end: &State) -> Result<Delivery, Error> {
        self.change(id, now, |delivery| match &delivery.state {
            state if state == end => Ok(None),
            State::Pending
            | State::Failed {
                retry_ms: Some(_), ..
            } => Ok(Some(end.clone())),
            State::InFlight => Err(Error::InFlight),
            State::Unknown { .. } => Err(Error::CheckFirst),
            State::Confirmed(_)
            | State::Failed { .. }
            | State::Cancelled
            | State::Altered { .. } => Err(Error::Finished),
        })
        .await
    }

    /// A person or an explicit product rule accepts that an unknown message may
    /// arrive twice. Never call this only because the program restarted.
    ///
    /// # Errors
    /// Fails unless the result is unknown.
    pub async fn accept_duplicate(&self, id: &str, now: At) -> Result<Delivery, Error> {
        self.unknown_to(id, now, &State::Pending).await
    }

    /// Give up on a message whose arrival nobody can find out.
    ///
    /// # Errors
    /// Fails unless the result is unknown.
    pub async fn give_up(&self, id: &str, now: At) -> Result<Delivery, Error> {
        let reason = "it is unknown whether this arrived".into();
        let end = State::Failed {
            reason,
            retry_ms: None,
        };
        self.unknown_to(id, now, &end).await
    }

    async fn unknown_to(&self, id: &str, now: At, to: &State) -> Result<Delivery, Error> {
        self.change(id, now, |delivery| match &delivery.state {
            State::Unknown { .. } => Ok(Some(to.clone())),
            _ => Err(Error::Invalid("the result of this delivery is not unknown")),
        })
        .await
    }

    /// Call once at the start, before anything sends. What was in flight when the
    /// program ended becomes unknown. Returns every delivery that is unknown now.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn recover(&self, now: At) -> Result<Vec<Delivery>, Error> {
        let mut unknown = Vec::new();
        for delivery in self.open().await? {
            let delivery = self.change(&delivery.id, now, |delivery| {
                Ok((delivery.state == State::InFlight).then(|| State::Unknown {
                    reason: "the program ended during the attempt".into(),
                }))
            });
            let delivery = delivery.await?;
            if matches!(delivery.state, State::Unknown { .. }) {
                unknown.push(delivery);
            }
        }
        Ok(unknown)
    }

    /// After a restore: each message that was still to be sent may have gone out
    /// since the backup, by one more attempt whose result nobody knows.
    pub(crate) async fn settle_restored(&self, now: At) -> Result<(), Error> {
        for delivery in self.open().await? {
            let at = match delivery.state {
                State::Pending => now,
                State::Failed {
                    retry_ms: Some(at), ..
                } => At(at.max(now.0)),
                _ => continue,
            };
            self.claim(&delivery.id, at).await?;
        }
        self.recover(now).await.map(drop)
    }

    /// Ends that the product has not written to its journal yet.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn notices(&self) -> Result<Vec<Notice>, Error> {
        let found = list(self.store, NOTICES).await?;
        Ok(found.into_iter().map(|(.., notice)| notice).collect())
    }

    /// The journal holds this notice now. Pass it back as it was read: a late
    /// receipt that replaced it meanwhile stays.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn noted(&self, notice: &Notice) -> Result<(), Error> {
        let key = format!("{NOTICES}{}", notice.delivery);
        let once = async || match read::<Notice>(self.store, &key).await? {
            Some((version, saved)) if saved == *notice => {
                self.store
                    .commit(vec![Change::remove(key.clone(), version)])
                    .await
            }
            _ => Ok(()),
        };
        Ok(again!(RowError, once())?)
    }

    /// Drop deliveries that ended before `before` and are in the journal. Their
    /// IDs are then free, so keep them for as long as the product might repeat one.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn forget(&self, before: At) -> Result<(), Error> {
        let once = async || {
            let mut changes = Vec::new();
            for (key, version, delivery) in list::<Delivery>(self.store, ITEMS).await? {
                let notice = format!("{NOTICES}{}", delivery.id);
                if !delivery.state.open()
                    && delivery.changed_ms < before.0
                    && self.store.get(&notice).await?.is_none()
                {
                    changes.push(Change::remove(key, version));
                }
            }
            if changes.is_empty() {
                return Ok(());
            }
            self.store.commit(changes).await
        };
        Ok(again!(RowError, once())?)
    }
}
