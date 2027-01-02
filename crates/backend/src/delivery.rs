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
//!
//! # After a restored backup
//!
//! The rows are then older than what was sent. A store that has an
//! [attempt ledger](psys_outlets::delivery::Attempts) keeps each attempt there
//! too, before it goes out. Before a delivery is sent its row is brought up to that
//! ledger, which no restore takes back. The ledger also keeps the SHA-256 of what an
//! ID names, so that an ID from after the backup cannot name another message and
//! pass for delivered.
use crate::{Error, OPEN, channel::Outbound};
pub use psys_channel::{Found, Receipt, Sent};
use psys_outlets::{
    commit::Unsure,
    delivery::{Attempts, Stage, Standing},
    rows::{Change, RowError, RowStore as Store, again, list, named, read, sha256},
};
use psys_types::At;
use serde::{Deserialize, Serialize};

const ITEMS: &str = "delivery/item/";
const NOTICES: &str = "delivery/notice/";

/// A receipt from the ledger of attempts.
fn proved(proof: String, now: At) -> Receipt {
    serde_json::from_str(&proof).unwrap_or(Receipt {
        message: proof,
        at_ms: now.0,
    })
}

/// `Planned`, `Dispatching`, `Uncertain`, `Delivered` and `Failed` are the states
/// of sending. The other two end a delivery that is not to be sent any more.
// The stored names are older than these and stay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[serde(rename = "pending")]
    Planned,
    #[serde(rename = "in_flight")]
    Dispatching,
    #[serde(rename = "confirmed")]
    Delivered(Receipt),
    /// `retry_ms` says from when it may be tried again. `None` is final.
    Failed {
        reason: String,
        retry_ms: Option<u64>,
    },
    /// It may have arrived. Nothing sends it again before someone has looked.
    #[serde(rename = "unknown")]
    Uncertain { reason: String },
    /// Withdrawn before it was sent, or before it was sent again.
    Cancelled,
    /// The messenger or the product holds other content than was recorded.
    Altered { reason: String },
}

impl State {
    /// How a delivery that is over ended, with the word for its notice.
    fn end(&self) -> Option<(&'static str, Result<Receipt, String>)> {
        match self {
            Self::Delivered(receipt) => Some(("confirmed", Ok(receipt.clone()))),
            Self::Failed {
                reason,
                retry_ms: None,
            } => Some(("failed", Err(reason.clone()))),
            Self::Cancelled => Some(("cancelled", Err("cancelled".into()))),
            Self::Altered { reason } => Some(("altered", Err(reason.clone()))),
            Self::Planned | Self::Dispatching | Self::Failed { .. } | Self::Uncertain { .. } => {
                None
            }
        }
    }

    fn open(&self) -> bool {
        self.end().is_none()
    }

    /// Ended without a proof that it arrived. One that comes late still counts.
    fn unproved_end(&self) -> bool {
        !self.open() && !matches!(self, Self::Delivered(_) | Self::Altered { .. })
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

fn unrecorded(error: Unsure) -> Error {
    Error::Ledger(error.0)
}

/// Whether the ledger has this ID for another message than the one with `digest`.
async fn names_another(ledger: &dyn Attempts, id: &str, digest: &str) -> Result<bool, Unsure> {
    let first = ledger.content(id).await?;
    Ok(first.is_some_and(|first| first != digest))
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
    /// Refuses an ID that already names another message, also if only the ledger of
    /// attempts knows that one, and a message that contradicts itself.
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
            // If the ledger cannot be read now, [`Self::caught_up`] asks it again
            // before anything is sent.
            if let Some(ledger) = self.store.attempts()
                && let Ok(true) = names_another(ledger, id, &digest).await
            {
                return Err(Error::ReusedId);
            }
            let delivery = Delivery {
                id: id.into(),
                digest: digest.clone(),
                message: Some(message.clone()),
                state: State::Planned,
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

    /// The receipt under this ID, also if only the ledger of attempts has it. Nothing
    /// has to be recorded under the ID here.
    ///
    /// # Errors
    /// Fails if the store or the ledger cannot be read.
    pub async fn arrived(&self, id: &str, now: At) -> Result<Option<Receipt>, Error> {
        if let Some(State::Delivered(receipt)) = self.get(id).await?.map(|own| own.state) {
            return Ok(Some(receipt));
        }
        let Some(ledger) = self.store.attempts() else {
            return Ok(None);
        };
        let standing = ledger.standing(id).await.map_err(unrecorded)?;
        Ok(match standing.map(|last| last.stage) {
            Some(Stage::Delivered(proof)) => Some(proved(proof, now)),
            _ => None,
        })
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
            if state == State::Dispatching {
                delivery.attempts += 1;
            }
            delivery.state = state;
            self.save(version, was_open, delivery, now).await
        };
        again!(Error, once())
    }

    /// Replace the row that had this version, with everything that an end brings.
    async fn save(
        &self,
        version: u64,
        was_open: bool,
        mut delivery: Delivery,
        now: At,
    ) -> Result<Delivery, Error> {
        let id = &delivery.id;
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
                delivery: id.clone(),
                end,
            };
            changes.push(Change::put(notice, old, &told)?);
        }
        changes.push(Change::put(format!("{ITEMS}{id}"), version, &delivery)?);
        self.store.commit(changes).await?;
        Ok(delivery)
    }

    /// The delivery, brought up to what the ledger of attempts says. Its row can be
    /// older, because a restored backup or a journal from one brought it back, or
    /// because the program ended between the two. [`Self::claim`] starts with this.
    /// Ask it first as well before you end a delivery so that another takes its place.
    /// If the ledger has the ID for another message, this one ends as
    /// [`State::Altered`], unsent.
    ///
    /// # Errors
    /// Fails if there is no such delivery, or the store or the ledger cannot be read.
    pub async fn caught_up(&self, id: &str, now: At) -> Result<Delivery, Error> {
        let Some(ledger) = self.store.attempts() else {
            return self.get(id).await?.ok_or(Error::NoSuch);
        };
        let key = format!("{ITEMS}{id}");
        let once = async || {
            let Some((version, mut delivery)) = read::<Delivery>(self.store, &key).await? else {
                return Err(Error::NoSuch);
            };
            if delivery.state.unproved_end() {
                // Nothing is sent from here, so an unreadable ledger changes nothing.
                // Neither does the proof of another message.
                if !matches!(names_another(ledger, id, &delivery.digest).await, Ok(false)) {
                    return Ok(delivery);
                }
                let standing = ledger.standing(id).await.ok().flatten();
                let Some(Standing {
                    attempt,
                    stage: Stage::Delivered(proof),
                }) = standing
                else {
                    return Ok(delivery);
                };
                delivery.attempts = delivery.attempts.max(attempt);
                delivery.state = State::Delivered(proved(proof, now));
                return self.save(version, false, delivery, now).await;
            }
            // Whoever sends it right now records the end.
            if !delivery.state.open() || delivery.state == State::Dispatching {
                return Ok(delivery);
            }
            let another = names_another(ledger, id, &delivery.digest).await;
            if another.map_err(unrecorded)? {
                let reason = "this ID already named another message".into();
                delivery.state = State::Altered { reason };
                return self.save(version, true, delivery, now).await;
            }
            let Some(standing) = ledger.standing(id).await.map_err(unrecorded)? else {
                return Ok(delivery);
            };
            let (at, had) = (standing.attempt, delivery.attempts);
            let uncertain = matches!(delivery.state, State::Uncertain { .. });
            let (state, attempts) = match standing.stage {
                Stage::Delivered(proof) => {
                    let receipt = proved(proof, now);
                    (Some(State::Delivered(receipt)), at.max(had))
                }
                // The row knows this attempt, and what was decided about it stands.
                Stage::Dispatching | Stage::Uncertain if at <= had => (None, had),
                Stage::Dispatching | Stage::Uncertain => {
                    let reason = "the ledger has an attempt that this record lacks".into();
                    (Some(State::Uncertain { reason }), at)
                }
                Stage::Failed { .. } if at < had || (at == had && !uncertain) => (None, had),
                // It sets no time, so a time that the row has stays.
                Stage::Failed { retry_ms: Some(0) } => (uncertain.then_some(State::Planned), at),
                Stage::Failed { retry_ms } => {
                    let reason = "the ledger has a refusal that this record lacks".into();
                    (Some(State::Failed { reason, retry_ms }), at)
                }
                // Allowed, and not begun.
                Stage::Planned if uncertain && at >= had => (Some(State::Planned), at - 1),
                Stage::Planned => (None, had.max(at - 1)),
            };
            if state.is_none() && attempts == had {
                return Ok(delivery);
            }
            delivery.attempts = attempts;
            delivery.state = state.unwrap_or(delivery.state);
            self.save(version, true, delivery, now).await
        };
        again!(Error, once())
    }

    /// Take the right to send once. Only one caller gets it.
    ///
    /// # Errors
    /// [`Error::CheckFirst`] if an earlier attempt may have arrived,
    /// [`Error::NotDurable`] inside a transaction that is still open, and
    /// [`Error::Ledger`] if the ledger of attempts does not take this one.
    pub async fn claim(&self, id: &str, now: At) -> Result<Attempt, Error> {
        if !self.store.durable() {
            return Err(Error::NotDurable);
        }
        self.caught_up(id, now).await?;
        let delivery = self.take(id, now).await?;
        if let Some(ledger) = self.store.attempts()
            && let Err(error) = Self::begin(ledger, &delivery).await
        {
            // Nothing went out. If this fails too, the attempt counts as unknown.
            let _ = self.put_back(id, delivery.attempts, now).await;
            return Err(unrecorded(error));
        }
        let message = delivery
            .message
            .ok_or_else(|| Error::Damaged(format!("{ITEMS}{id}")))?;
        Ok(Attempt {
            number: delivery.attempts,
            message,
        })
    }

    async fn begin(ledger: &dyn Attempts, delivery: &Delivery) -> Result<(), Unsure> {
        let (id, attempt) = (&*delivery.id, delivery.attempts);
        if ledger.content(id).await?.is_none() {
            ledger.name(id, &delivery.digest).await?;
        }
        // Somebody else can have named it since it was last looked at.
        if names_another(ledger, id, &delivery.digest).await? {
            return Err(Unsure("this ID already names another message".into()));
        }
        // The row was free to go. Somebody decided that about an earlier attempt
        // whose end the ledger does not know.
        let open = |stage: &Stage| matches!(stage, Stage::Dispatching | Stage::Uncertain);
        let standing = ledger.standing(id).await?;
        if standing.is_some_and(|last| last.attempt < attempt && open(&last.stage)) {
            ledger.record(id, attempt, Stage::Planned).await?;
        }
        ledger.begin(id, attempt).await
    }

    async fn put_back(&self, id: &str, attempt: u32, now: At) -> Result<(), Error> {
        let key = format!("{ITEMS}{id}");
        let once = async || match read::<Delivery>(self.store, &key).await? {
            Some((version, mut delivery))
                if delivery.state == State::Dispatching && delivery.attempts == attempt =>
            {
                delivery.attempts -= 1;
                delivery.state = State::Planned;
                self.save(version, true, delivery, now).await.map(drop)
            }
            _ => Ok(()),
        };
        again!(Error, once())
    }

    /// Mark the delivery as under way, in its row alone.
    async fn take(&self, id: &str, now: At) -> Result<Delivery, Error> {
        self.change(id, now, |delivery| match &delivery.state {
            State::Planned => Ok(Some(State::Dispatching)),
            State::Failed {
                retry_ms: Some(at), ..
            } if *at <= now.0 => Ok(Some(State::Dispatching)),
            State::Failed {
                retry_ms: Some(at), ..
            } => Err(Error::NotYet(*at)),
            State::Dispatching => Err(Error::InFlight),
            State::Uncertain { .. } => Err(Error::CheckFirst),
            State::Delivered(_)
            | State::Failed { .. }
            | State::Cancelled
            | State::Altered { .. } => Err(Error::Finished),
        })
        .await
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
        // The ledger and the row get the same time, whenever somebody reads them.
        let retry = |after: Option<u64>| after.map(|after| now.0.saturating_add(after));
        let stage = match &sent {
            Sent::Delivered(receipt) => {
                Stage::Delivered(serde_json::to_string(receipt).unwrap_or_default())
            }
            Sent::Refused { retry_after_ms, .. } => Stage::Failed {
                retry_ms: retry(*retry_after_ms),
            },
            Sent::Unknown { .. } => Stage::Uncertain,
        };
        let logged = self.log(id, attempt, stage, |state| *state == State::Dispatching);
        let logged = logged.await?;
        let step = |delivery: &Delivery| {
            if attempt == 0 || attempt > delivery.attempts {
                return Err(Error::Invalid("there was no such attempt"));
            }
            let current = delivery.state == State::Dispatching && delivery.attempts == attempt;
            Ok(match &sent {
                Sent::Delivered(_)
                    if matches!(delivery.state, State::Delivered(_) | State::Altered { .. }) =>
                {
                    None
                }
                Sent::Delivered(receipt) => Some(State::Delivered(receipt.clone())),
                _ if !current => None,
                Sent::Refused {
                    reason,
                    retry_after_ms,
                } => Some(State::Failed {
                    reason: reason.clone(),
                    retry_ms: retry(*retry_after_ms),
                }),
                Sent::Unknown { reason } => Some(State::Uncertain {
                    reason: reason.clone(),
                }),
            })
        };
        let delivery = self.change(id, now, step).await?;
        logged.map(|()| delivery)
    }

    /// Tell the ledger of attempts how one ended. Proof of arrival always counts,
    /// even if the record is gone. Anything else counts for the newest attempt in
    /// a state that `fits`. The inner error must not keep the row from being saved.
    async fn log(
        &self,
        id: &str,
        attempt: u32,
        stage: Stage,
        fits: impl Fn(&State) -> bool,
    ) -> Result<Result<(), Error>, Error> {
        let Some(ledger) = self.store.attempts() else {
            return Ok(Ok(()));
        };
        let delivery = self.get(id).await?;
        let counts = match &delivery {
            _ if attempt == 0 => false,
            None => matches!(stage, Stage::Delivered(_)),
            Some(own) if matches!(stage, Stage::Delivered(_)) => attempt <= own.attempts,
            Some(own) => attempt == own.attempts && fits(&own.state),
        };
        if !counts {
            return Ok(Ok(()));
        }
        let logged = ledger.record(id, attempt, stage).await;
        Ok(logged.map_err(unrecorded))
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
                    State::Planned
                } else {
                    let reason = "the messenger holds other content under this ID".into();
                    State::Altered { reason }
                };
                let uncertain = |state: &State| matches!(state, State::Uncertain { .. });
                let logged = if found == Found::Absent {
                    let absent = Stage::Failed { retry_ms: Some(0) };
                    self.log(id, attempt, absent, uncertain).await?
                } else {
                    Ok(())
                };
                let delivery = self.change(id, now, |delivery| {
                    let same = delivery.attempts == attempt;
                    Ok((same && uncertain(&delivery.state)).then(|| next.clone()))
                });
                let delivery = delivery.await?;
                logged.map(|()| delivery)
            }
            Found::Unknown => self.get(id).await?.ok_or(Error::NoSuch),
        }
    }

    /// Take back a delivery that is not on its way. Its words leave the ledger
    /// and it never goes out. The ID stays taken. Cancelling again is harmless.
    ///
    /// If an earlier attempt may have arrived and a receipt for it comes after
    /// all, the delivery becomes [`State::Delivered`].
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
            State::Planned
            | State::Failed {
                retry_ms: Some(_), ..
            } => Ok(Some(end.clone())),
            State::Dispatching => Err(Error::InFlight),
            State::Uncertain { .. } => Err(Error::CheckFirst),
            State::Delivered(_)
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
        self.unknown_to(id, now, &State::Planned).await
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
            State::Uncertain { .. } => Ok(Some(to.clone())),
            _ => Err(Error::Invalid("the result of this delivery is not unknown")),
        })
        .await
    }

    /// Whoever was sending this one has ended, so what came of it is unknown and the
    /// next delivery looks first. The caller has to know that nobody sends it now,
    /// for example because it holds the lock that a sender keeps. Anything that is
    /// not under way stays as it is.
    ///
    /// # Errors
    /// Fails if there is no such delivery or the store does.
    pub async fn cut_off(&self, id: &str, now: At) -> Result<Delivery, Error> {
        let delivery = self.get(id).await?.ok_or(Error::NoSuch)?;
        if delivery.state != State::Dispatching {
            return Ok(delivery);
        }
        let reason = "it was cut off while it was sent".into();
        let lost = Sent::Unknown { reason };
        self.settle(id, delivery.attempts, lost, now).await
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
                Ok(
                    (delivery.state == State::Dispatching).then(|| State::Uncertain {
                        reason: "the program ended during the attempt".into(),
                    }),
                )
            });
            let delivery = delivery.await?;
            if matches!(delivery.state, State::Uncertain { .. }) {
                unknown.push(delivery);
            }
        }
        Ok(unknown)
    }

    /// After a restore: each message that was still to be sent may have gone out
    /// since the backup. The ledger of attempts knows: what it has never seen did not
    /// go out and may go now. Without a ledger that answers, count one more attempt
    /// whose result nobody knows.
    pub(crate) async fn settle_restored(&self, now: At) -> Result<(), Error> {
        let open = self.open().await?;
        for delivery in &open {
            let at = match delivery.state {
                State::Planned => now,
                State::Failed {
                    retry_ms: Some(at), ..
                } => At(at.max(now.0)),
                _ => continue,
            };
            // An unreadable ledger must not keep the store closed.
            let known = match self.store.attempts() {
                Some(ledger) => ledger.standing(&delivery.id).await.is_ok(),
                None => false,
            };
            if !known {
                self.take(&delivery.id, at).await?;
            }
        }
        self.recover(now).await?;
        if self.store.attempts().is_none() {
            return Ok(());
        }
        // A receipt can also have come for one that was given up or cancelled.
        let all = list::<Delivery>(self.store, ITEMS).await?;
        let unproved = |own: &Delivery| own.state.open() || own.state.unproved_end();
        for (.., delivery) in all.into_iter().filter(|(.., own)| unproved(own)) {
            match self.caught_up(&delivery.id, now).await {
                Ok(_) => {}
                Err(Error::Ledger(_)) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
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

    /// Drop deliveries that ended before `before` and are in the journal, if `of`
    /// accepts their ID. Parts of a product that share a store each drop only their
    /// own. The IDs are then free, so keep them for as long as the product might
    /// repeat one.
    /// An ID that arrived or was refused for good according to a ledger of attempts
    /// is never free again.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn forget(&self, before: At, of: impl Fn(&str) -> bool + Sync) -> Result<(), Error> {
        let once = async || {
            let mut changes = Vec::new();
            for (key, version, delivery) in list::<Delivery>(self.store, ITEMS).await? {
                let notice = format!("{NOTICES}{}", delivery.id);
                if !delivery.state.open()
                    && delivery.changed_ms < before.0
                    && of(&delivery.id)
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
