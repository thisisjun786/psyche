// SPDX-License-Identifier: AGPL-3.0-only
//! Cumulative provider observations for one send, including interrupted sends.
use crate::{model::Model, wire};
use psys_types::{At, Entry, Format, Item, ModelError, Receipt, Reset, Usage, Wire};
use serde_json::Value;
use std::sync::Arc;

/// Keep the native input count until normalization. Responses may report
/// the inclusive input and cached counts in separate observations.
pub struct Observations {
    format: Format,
    input: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
    output: Option<u64>,
}

impl Observations {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            input: None,
            read: None,
            written: None,
            output: None,
        }
    }

    /// Feed the provider's `usage` object. Counts replace earlier readings.
    pub fn observe(&mut self, usage: &Value) {
        self.input = usage["input_tokens"].as_u64().or(self.input);
        self.output = usage["output_tokens"].as_u64().or(self.output);
        let read = match self.format {
            Format::Messages => {
                self.written = usage["cache_creation_input_tokens"]
                    .as_u64()
                    .or(self.written);
                &usage["cache_read_input_tokens"]
            }
            Format::Responses => {
                self.written = usage["input_tokens_details"]["cache_write_tokens"]
                    .as_u64()
                    .or_else(|| usage["cache_creation_input_tokens"].as_u64())
                    .or(self.written);
                &usage["input_tokens_details"]["cached_tokens"]
            }
        };
        self.read = read.as_u64().or(self.read);
    }

    /// `Usage.input` counts plain input only. The gateway supplies identities.
    pub fn usage(&self, model: Option<String>, account: Option<String>) -> Usage {
        Usage {
            input: match self.format {
                Format::Messages => self.input,
                Format::Responses => self.input.zip(self.read).and_then(|(n, read)| {
                    n.checked_sub(read)?.checked_sub(self.written.unwrap_or(0))
                }),
            },
            cache_read: self.read,
            cache_write: self.written,
            output: self.output,
            model,
            account,
            route: None,
            failure: None,
        }
    }
}

// A provider can replace one cumulative count without repeating the others.
pub fn merge(total: &mut Usage, update: Usage) {
    total.input = update.input.or(total.input);
    total.cache_read = update.cache_read.or(total.cache_read);
    total.cache_write = update.cache_write.or(total.cache_write);
    total.output = update.output.or(total.output);
    total.model = update.model.or_else(|| total.model.take());
    total.account = update.account.or_else(|| total.account.take());
    total.route = update.route.or_else(|| total.route.take());
    total.failure = update.failure.or(total.failure);
}

/// Whether a send that released no output was turned away before generation.
/// A timeout or a broken connection leaves that unknown.
pub fn declined(error: &ModelError, usage: &Usage) -> bool {
    match error {
        ModelError::TooLong | ModelError::Refused(_) => true,
        ModelError::Cancelled => false,
        _ => usage.failure.is_some_and(|failure| failure.declined),
    }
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
        let receipt = receipt(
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

/// Bind a fresh observer to a shared transport. Emit exactly once at the
/// end of each send, including on error or when a stream is dropped.
pub trait MeasuredModel: Model {
    fn observed(&self, emit: Arc<dyn Fn(Measurement) + Send + Sync>) -> Arc<dyn Model>;
}

/// Supplied by the caller even when the stream never produced a piece.
pub struct Attempt<'a> {
    pub rejected: bool,
    pub request: u64,
    pub attempt: u64,
    pub model: &'a str,
    pub format: Format,
    pub sent_ms: u64,
    pub first_piece_ms: Option<u64>,
    pub ended_ms: u64,
    pub reset: Option<Reset>,
}

pub fn receipt(
    attempt: Attempt<'_>,
    wire: &Wire,
    usage: Usage,
    previous: Option<(&Wire, &Receipt)>,
) -> Receipt {
    finish(
        attempt,
        wire,
        usage,
        previous.map(|(old, r)| (old.is_continued_by(wire), r)),
    )
}

/// Check the same message boundary after reopening, using the durable front.
pub fn receipt_after(
    attempt: Attempt<'_>,
    wire: &Wire,
    usage: Usage,
    previous: Option<&Receipt>,
) -> Receipt {
    use sha2::{Digest, Sha256};
    let prior = previous.map(|r| {
        let continued = r.front_len > 0
            && wire.ends.contains(&r.front_len)
            && wire
                .plain
                .get(..r.front_len)
                .is_some_and(|bytes| Sha256::digest(bytes)[..] == r.front);
        (continued, r)
    });
    finish(attempt, wire, usage, prior)
}

fn finish(
    attempt: Attempt<'_>,
    wire: &Wire,
    usage: Usage,
    previous: Option<(bool, &Receipt)>,
) -> Receipt {
    let (front_len, front) = wire::front(wire);
    let mut current = Receipt {
        rejected: attempt.rejected,
        request: attempt.request,
        attempt: attempt.attempt,
        model: attempt.model.into(),
        format: attempt.format,
        sent_ms: attempt.sent_ms,
        first_piece_ms: attempt.first_piece_ms,
        ended_ms: attempt.ended_ms,
        plain: usage.input,
        read: usage.cache_read,
        written: usage.cache_write,
        output: usage.output,
        actual_model: usage.model,
        account: usage.account,
        front_len,
        front,
        reset: attempt.reset,
        miss_reason: None,
        cost_usd: None,
        http_status: usage.failure.map(|failure| failure.status),
        retry_after_ms: usage.failure.and_then(|failure| failure.retry_after_ms),
        route: usage.route,
    };
    if !current.rejected {
        current.miss_reason =
            reason(previous.filter(|(_, r)| !r.rejected), &current).map(String::from);
    }
    current
}

pub fn total(receipt: &Receipt) -> Option<u64> {
    if receipt.rejected {
        return None;
    }
    let input = receipt.plain?.checked_add(receipt.read?)?;
    match receipt.format {
        Format::Messages => input.checked_add(receipt.written?),
        Format::Responses => input.checked_add(receipt.written.unwrap_or(0)),
    }
}

/// Whether the provider read nothing for this send. A route that hands over the
/// calls of one answer in several turns reports the later ones like this.
pub fn empty(receipt: &Receipt) -> bool {
    let counts = [receipt.plain, receipt.read, receipt.written];
    counts.iter().any(Option::is_some) && counts.iter().flatten().all(|count| *count == 0)
}

/// The receipt that the cache use of the next request is compared with: the last
/// one the provider read anything for. An empty one that began a new front stays,
/// since nothing before it can be the start of the next request.
pub fn preceding(items: &[Item]) -> Option<&Receipt> {
    items.iter().rev().find_map(|item| match &item.event {
        Entry::Used(r) if r.rejected || r.beside() => None,
        Entry::Used(r) if empty(r) && r.reset.is_none() => None,
        Entry::Used(r) => Some(&**r),
        _ => None,
    })
}

pub fn miss(previous: &Receipt, current: &Receipt) -> Option<bool> {
    let shared = total(previous)?.min(total(current)?);
    Some(shared.saturating_sub(current.read?) > 1024)
}

/// Only adjacent requests within five minutes enter this statistic.
pub fn below_half(previous: &Receipt, current: &Receipt) -> Option<bool> {
    if current.rejected || current.sent_ms.checked_sub(previous.ended_ms)? > 300_000 {
        return None;
    }
    Some(u128::from(current.read?) * 2 < u128::from(total(previous)?))
}

fn reason(previous: Option<(bool, &Receipt)>, current: &Receipt) -> Option<&'static str> {
    if let Some(reset) = current.reset {
        return Some(match reset {
            Reset::Shortened => "compaction",
            Reset::ModelChanged => "model_changed",
            Reset::Withdrawn => "withdrawn",
        });
    }
    let Some((continued, prior)) = previous else {
        return Some("first");
    };
    // A broken front is a defect even if the provider reports a shared hit.
    if !continued {
        return Some("prefix_changed");
    }
    if !miss(prior, current)? {
        return None;
    }
    if matches!((&prior.account, &current.account), (Some(a), Some(b)) if a != b) {
        return Some("account_changed");
    }
    // Time alone suggests expiry, it cannot establish eviction.
    if current.sent_ms.saturating_sub(prior.ended_ms) > 3_600_000 {
        return Some("expired");
    }
    Some("unknown")
}
