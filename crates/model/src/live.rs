// SPDX-License-Identifier: MIT
//! A single transport attempt. The runtime owns the retry budget and journal.
mod anthropic;
mod failure;
mod responses;
mod riya;
mod sse;
mod subscription;
mod transport;
use crate::usage::{self, Attempt};
use psyche_types::{At, Format, Receipt, Reset, Usage, Wire};
pub use responses::{recorded_diagnostic, responses_diagnostic};
pub use riya::{RiyaReceipt, keychain};
use std::sync::Arc;
pub use subscription::{
    AuthError, BrowserLogin, DeviceLogin, DevicePrompt, GrokSession, Login, OAuthClient, Provider,
    SETTLES_WITHIN, SignIn, Standing, Subscription, SubscriptionStop, codex_signed_in, settle,
    subscription_diagnostic,
};
pub use transport::{Connection, Gateway};
pub(crate) use transport::{http_client, loopback};

// Leave room for large parallel batches while bounding pending tool work
// and duplicate-ID checks before the caller can dispatch anything.
const MAX_CALLS: usize = 256;

pub trait Clock: Send + Sync {
    fn now(&self) -> At;
}

/// Per-send samples, including failed and cancelled sends.
#[derive(Clone)]
pub struct Measurement {
    pub rejected: bool,
    pub model: String,
    pub format: Format,
    pub sent: At,
    pub first_piece: Option<At>,
    pub ended: At,
    pub usage: Usage,
    /// The gateway's own decimal text, if it reported a cost.
    pub cost_usd: Option<String>,
    /// Safe to show after the caller has exhausted its retry budget.
    pub retry_reason: Option<&'static str>,
}

impl Measurement {
    pub fn receipt(
        self,
        number: (u64, u64),
        wire: &Wire,
        reset: Option<Reset>,
        prior: Option<(&Wire, &Receipt)>,
    ) -> Receipt {
        let cost_usd = self.cost_usd;
        let receipt = usage::receipt(
            Attempt {
                rejected: self.rejected,
                request: number.0,
                attempt: number.1,
                model: &self.model,
                format: self.format,
                sent_ms: self.sent.0,
                first_piece_ms: self.first_piece.map(|at| at.0),
                ended_ms: self.ended.0,
                reset,
            },
            wire,
            self.usage,
            prior,
        );
        Receipt {
            cost_usd,
            ..receipt
        }
    }
}

#[derive(Clone)]
struct Recorder {
    clock: Arc<dyn Clock>,
    emit: Arc<dyn Fn(Measurement) + Send + Sync>,
}

struct SendGuard<'a> {
    cancel: &'a psyche_types::Cancel,
    permit: Option<crate::budget::Permit>,
    completion: crate::budget::Completion,
    prompt: Option<u64>,
    rejected: bool,
    recorder: &'a Recorder,
    billing: Option<riya::Billing<'a>>,
    served: Option<subscription::Serving<'a>>,
    model: String,
    format: Format,
    sent: At,
    first_piece: Option<At>,
    usage: Usage,
    retry_reason: Option<&'static str>,
    /// Why a subscription account stopped, for the choice of another one.
    trouble: Option<subscription::grok::Trouble>,
}

impl Recorder {
    fn start<'a>(
        &'a self,
        model: String,
        format: Format,
        cancel: &'a psyche_types::Cancel,
    ) -> SendGuard<'a> {
        SendGuard {
            cancel,
            permit: None,
            completion: crate::budget::Completion::Interrupted,
            prompt: None,
            rejected: false,
            recorder: self,
            billing: None,
            served: None,
            model,
            format,
            sent: self.clock.now(),
            first_piece: None,
            usage: Usage::default(),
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
        let measurement = Measurement {
            rejected: self.rejected,
            model: std::mem::take(&mut self.model),
            format: self.format,
            sent: self.sent,
            first_piece: self.first_piece,
            ended: self.recorder.clock.now(),
            usage: std::mem::take(&mut self.usage),
            cost_usd: self.billing.as_ref().and_then(|b| b.cost.clone()),
            retry_reason: self.retry_reason,
        };
        if let Some(permit) = self.permit.take() {
            let billing = self.billing.as_ref();
            let mut charge = crate::budget::Charge::measured(
                &measurement.usage,
                billing.and_then(|b| b.prompt).or(self.prompt),
                billing.and_then(|b| b.cost.as_deref()),
            );
            if measurement.rejected {
                // Pre-output refusal counts are diagnostic. Keep any explicit bill.
                charge.tokens = 0;
                charge.incomplete = false;
            }
            if self.cancel.expired()
                && matches!(self.completion, crate::budget::Completion::Interrupted)
            {
                self.completion = crate::budget::Completion::Failed;
            }
            permit.finish(charge, self.completion);
        }
        if let Some(billing) = self.billing.take() {
            billing.finish(&measurement);
        }
        (self.recorder.emit)(measurement);
    }
}

/// All decoders validate the complete argument string before releasing any calls.
fn validate_arguments(args: &str) -> Result<(), psyche_types::ModelError> {
    let raw: &serde_json::value::RawValue =
        serde_json::from_str(args).map_err(|_| failure::malformed())?;
    if !raw.get().starts_with('{') {
        return Err(failure::malformed());
    }
    Ok(())
}
