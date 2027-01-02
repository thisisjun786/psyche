// SPDX-License-Identifier: AGPL-3.0-only
//! Work that a model may finish hours later. The caller hands it in, keeps the
//! [`Ticket`] in its own records and asks again until it ended. Nothing here
//! waits, so a caller can stop, restart and go on with the same ticket.
use crate::{BoxFuture, Cancel};
use psys_types::Usage;

/// One question without tools.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelayedWork {
    pub model: String,
    pub instructions: String,
    pub input: String,
    /// Empty leaves the choice to the provider.
    pub effort: String,
    /// Output tokens, thinking included.
    pub max_output: u32,
}

/// The provider's name for accepted work.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ticket(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Queued,
    Running,
    Done {
        text: String,
        usage: Usage,
    },
    /// The provider gave up. `code` is its own short word for the reason.
    Failed {
        code: String,
        usage: Usage,
    },
    Cancelled,
}

impl Progress {
    /// Whether asking again can bring nothing new.
    #[must_use]
    pub fn ended(&self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DelayedError {
    /// The provider read the request and will not take it as it is. The text
    /// is fixed and never the provider's.
    Refused(&'static str),
    /// Nothing was accepted or changed. Ask again after this time, if named.
    Later { after_ms: Option<u64> },
    /// No answer arrived, so the request may have taken effect. Handing the
    /// same work in again could run and bill it twice. Looking and cancelling
    /// are safe to repeat.
    Unknown,
    /// The provider does not know this ticket, or not any more.
    Gone,
    /// The caller stopped before anything was sent.
    Cancelled,
    /// The host held it back, so nobody was asked. It is no attempt.
    Held,
}

/// A provider of delayed work. The host chooses it.
pub trait Delayed: Send + Sync {
    /// Leave to hand in, kept until the hand-in is over. The host may let it wait for its turn
    /// here. `None` if other work of the host still goes first. Ask before writing anything
    /// down, since waiting is no attempt.
    fn room<'a>(&'a self, _: &'a Cancel) -> BoxFuture<'a, Option<Box<dyn Send + Sync + 'a>>> {
        Box::pin(async { Some(Box::new(()) as _) })
    }

    /// Hand in work. Record the ticket before anything else.
    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>>;

    /// Ask how it stands.
    fn look<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>>;

    /// Ask the provider to stop. Running work can still end in another way, so
    /// go by the returned progress.
    fn cancel<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>>;

    /// Delete the work and its answer at the provider, also after a withdrawal
    /// of what it was made from. Deleted work counts as success.
    fn forget<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<(), DelayedError>>;
}
