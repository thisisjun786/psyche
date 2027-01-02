// SPDX-License-Identifier: AGPL-3.0-only
//! A single transport attempt. The runtime owns the retry budget and journal.
mod anthropic;
mod catalog;
mod failure;
mod hub;
mod lend;
mod probe;
mod reading;
mod responses;
mod riya;
mod sse;
mod subscription;
mod transport;
pub use catalog::{Listing, Offered, codex_models};
pub(crate) use failure::classify;
pub use hub::HubConnection;
pub use lend::Lent;
use psys_outlets::usage::Measurement;
use psys_types::{At, Format, Usage};
pub use responses::{recorded_diagnostic, responses_diagnostic};
pub use riya::{RiyaReceipt, keychain};
pub(crate) use riya::{is_reference, load_key};
use std::sync::{Arc, Mutex, PoisonError};
pub use subscription::{
    AuthError, BrowserLogin, ClientLogin, ClientStep, Cutoff, DeviceLogin, DevicePrompt,
    GrokSession, Login, OAuthClient, Provider, SETTLES_WITHIN, SignIn, Standing, Subscription,
    codex_signed_in, settle, subscription_diagnostic,
};
pub use transport::{Connection, Gateway};
pub(crate) use transport::{http_client, loopback};

// Leave room for large parallel batches while bounding pending tool work
// and duplicate-ID checks before the caller can dispatch anything.
const MAX_CALLS: usize = 256;

pub trait Clock: Send + Sync {
    fn now(&self) -> At;
}

#[derive(Clone)]
struct Recorder {
    clock: Arc<dyn Clock>,
    emit: Arc<dyn Fn(Measurement) + Send + Sync>,
    /// Receives what the measurement leaves out, just before `emit`.
    witness: Option<Arc<Mutex<Seen>>>,
}

#[derive(Clone, Copy, Default)]
struct Seen {
    thought: Thought,
    /// Every token of the prompt, also where the parts are not all known.
    prompt: Option<u64>,
}

/// Signs of thinking that the released pieces do not carry.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Thought {
    /// The provider's own count.
    tokens: Option<u64>,
    /// Thinking arrived in a form that is not recorded.
    seen: bool,
}

impl From<crate::relay::ThinkingData> for Thought {
    fn from(data: crate::relay::ThinkingData) -> Self {
        Self {
            tokens: data.tokens,
            seen: data.seen,
        }
    }
}

impl Thought {
    /// Later counts replace earlier ones. Seen thinking stays seen.
    fn merge(&mut self, update: Self) {
        self.tokens = update.tokens.or(self.tokens);
        self.seen |= update.seen;
    }
}

struct SendGuard<'a> {
    cancel: &'a psys_types::Cancel,
    permit: Option<crate::meter::Permit>,
    completion: psys_outlets::budget::Completion,
    prompt: Option<u64>,
    rejected: bool,
    recorder: &'a Recorder,
    billing: Option<riya::Billing<'a>>,
    served: Option<subscription::Serving<'a>>,
    /// Its place on a subscription account, given back at the end.
    seat: Option<subscription::Seat>,
    /// The charge that a hub reported.
    cost: Option<String>,
    model: String,
    format: Format,
    sent: At,
    first_piece: Option<At>,
    usage: Usage,
    thought: Thought,
    retry_reason: Option<&'static str>,
    /// Why a subscription account stopped, for the choice of another one.
    trouble: Option<subscription::grok::Trouble>,
}

impl Recorder {
    fn start<'a>(
        &'a self,
        model: String,
        format: Format,
        cancel: &'a psys_types::Cancel,
    ) -> SendGuard<'a> {
        SendGuard {
            cancel,
            permit: None,
            completion: psys_outlets::budget::Completion::Interrupted,
            prompt: None,
            rejected: false,
            recorder: self,
            billing: None,
            served: None,
            seat: None,
            cost: None,
            model,
            format,
            sent: self.clock.now(),
            first_piece: None,
            usage: Usage::default(),
            thought: Thought::default(),
            retry_reason: None,
            trouble: None,
        }
    }
}

impl SendGuard<'_> {
    fn received(&mut self) {
        self.first_piece
            .get_or_insert_with(|| self.recorder.clock.now());
    }
}

impl Drop for SendGuard<'_> {
    fn drop(&mut self) {
        if let Some(witness) = &self.recorder.witness {
            *witness.lock().unwrap_or_else(PoisonError::into_inner) = Seen {
                thought: self.thought,
                prompt: self.billing.as_ref().and_then(|b| b.prompt).or(self.prompt),
            };
        }
        let measurement = Measurement {
            rejected: self.rejected,
            model: std::mem::take(&mut self.model),
            format: self.format,
            sent: self.sent,
            first_piece: self.first_piece,
            ended: self.recorder.clock.now(),
            usage: std::mem::take(&mut self.usage),
            cost_usd: match &self.billing {
                Some(billing) => billing.cost.clone(),
                None => self.cost.take(),
            },
            retry_reason: self.retry_reason,
        };
        if let Some(permit) = self.permit.take() {
            let billing = self.billing.as_ref();
            let mut charge = psys_outlets::budget::Charge::measured(
                &measurement.usage,
                billing.and_then(|b| b.prompt).or(self.prompt),
                measurement.cost_usd.as_deref(),
            );
            if measurement.rejected {
                // Pre-output refusal counts are diagnostic. Keep any explicit bill.
                charge.tokens = 0;
                charge.incomplete = false;
            }
            if self.cancel.expired()
                && matches!(
                    self.completion,
                    psys_outlets::budget::Completion::Interrupted
                )
            {
                self.completion = psys_outlets::budget::Completion::Failed;
            }
            permit.finish(charge, self.completion);
        }
        if let Some(billing) = self.billing.take() {
            billing.finish(&measurement);
        }
        drop(self.seat.take());
        (self.recorder.emit)(measurement);
    }
}

/// All decoders validate the complete argument string before releasing any calls.
fn validate_arguments(args: &str) -> Result<(), psys_types::ModelError> {
    let raw: &serde_json::value::RawValue =
        serde_json::from_str(args).map_err(|_| failure::malformed())?;
    if !raw.get().starts_with('{') {
        return Err(failure::malformed());
    }
    Ok(())
}
