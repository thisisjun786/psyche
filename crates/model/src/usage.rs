// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Cumulative provider observations for one send, including interrupted sends.
use crate::wire;
use psyche_types::{Format, Receipt, Reset, Usage, Wire};
use serde_json::Value;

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
        }
    }
}

/// Supplied by the caller even when the stream never produced a piece.
pub struct Attempt<'a> {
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
    };
    current.miss_reason = reason(previous, &current).map(String::from);
    current
}

pub fn total(receipt: &Receipt) -> Option<u64> {
    let input = receipt.plain?.checked_add(receipt.read?)?;
    match receipt.format {
        Format::Messages => input.checked_add(receipt.written?),
        Format::Responses => input.checked_add(receipt.written.unwrap_or(0)),
    }
}

pub fn miss(previous: &Receipt, current: &Receipt) -> Option<bool> {
    let shared = total(previous)?.min(total(current)?);
    Some(shared.saturating_sub(current.read?) > 1024)
}

/// Only adjacent requests within five minutes enter this statistic.
pub fn below_half(previous: &Receipt, current: &Receipt) -> Option<bool> {
    if current.sent_ms.checked_sub(previous.ended_ms)? > 300_000 {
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
