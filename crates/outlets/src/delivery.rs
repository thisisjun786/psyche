// SPDX-License-Identifier: AGPL-3.0-only
//! The two parts every Core shares: a clock that only measures time, and a
//! delivery that only transports. Neither judges a message, and neither can
//! silence one. Silence belongs to the device or the messenger.
use crate::{BoxFuture, commit::Unsure};
use std::io;

/// One message to one recipient. The ID names the act for good, so a retry
/// repeats it and a new message needs a new one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: String,
    pub to: String,
    pub text: String,
}

impl Message {
    /// The key of the receipt. The length keeps recipient and ID apart.
    #[must_use]
    pub fn key(&self) -> String {
        format!("message/{}:{}/{}", self.to.len(), self.to, self.id)
    }
}

/// What a time was set for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Due {
    /// The person scheduled it.
    Schedule(Message),
    /// An agent said that it would report.
    Promise(Message),
    /// The next step of a space, by its ID.
    Space(String),
    /// A greeting or check-in that the Core declared, by its name.
    CheckIn(String),
}

/// Where the clock hands a time that has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// To delivery as it is. Nobody judges it again.
    Deliver(Message),
    Clotho(String),
    /// Lachesis judges whether to speak.
    Lachesis(String),
}

impl Due {
    #[must_use]
    pub fn route(self) -> Route {
        match self {
            Self::Schedule(message) | Self::Promise(message) => Route::Deliver(message),
            Self::Space(space) => Route::Clotho(space),
            Self::CheckIn(name) => Route::Lachesis(name),
        }
    }
}

/// Lachesis, as far as a check-in needs it. `None` stays silent.
pub trait Judge: Send + Sync {
    fn check_in<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<Message>, Unsure>>;
}

/// Clotho, as far as the clock needs it.
pub trait Spaces: Send + Sync {
    fn tick<'a>(&'a self, space: &'a str) -> BoxFuture<'a, Result<(), Unsure>>;
}

/// A messenger. It returns once the other side has the message or cannot say.
pub trait Transport: Send + Sync {
    /// # Errors
    /// The message may have arrived all the same.
    fn send(&self, message: &Message) -> io::Result<()>;
}

/// Receipts that outlive the process and a restored backup.
pub trait Receipts: Send + Sync {
    /// Record `key`, then call `send` at most once. A key that was recorded
    /// before never sends again, whatever became of it.
    ///
    /// # Errors
    /// Nothing was sent, and the same key may be tried again.
    fn once(&self, key: &str, send: &mut dyn FnMut() -> io::Result<()>) -> Result<Sent, Unsure>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Now,
    /// An earlier attempt has the receipt.
    Before,
    /// It started and nobody knows how it ended. Ask the messenger or the
    /// person before a new message. This one is not sent again.
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Message(Sent),
    /// Lachesis judged a check-in and stayed silent.
    Silent,
    /// Clotho took the time.
    Space,
}

/// Hand one time to whom it belongs. `receipts` and `transport` can block, so
/// an async host calls this where blocking is allowed.
///
/// # Errors
/// An engine or the receipts could not confirm. Hand in the same `Due` again.
pub async fn hand_over(
    due: Due,
    judge: &dyn Judge,
    spaces: &dyn Spaces,
    receipts: &dyn Receipts,
    transport: &dyn Transport,
) -> Result<Outcome, Unsure> {
    let message = match due.route() {
        Route::Deliver(message) => message,
        Route::Lachesis(name) => match judge.check_in(&name).await? {
            Some(message) => message,
            None => return Ok(Outcome::Silent),
        },
        Route::Clotho(space) => {
            spaces.tick(&space).await?;
            return Ok(Outcome::Space);
        }
    };
    deliver(&message, receipts, transport).map(Outcome::Message)
}

/// Send a message at most once, over retries, restarts and restored backups.
///
/// # Errors
/// The receipts could not be written. Nothing was sent.
pub fn deliver(
    message: &Message,
    receipts: &dyn Receipts,
    transport: &dyn Transport,
) -> Result<Sent, Unsure> {
    receipts.once(&message.key(), &mut || transport.send(message))
}
