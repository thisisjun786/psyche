// SPDX-License-Identifier: AGPL-3.0-only
//! One send. Dropping it at any point still settles the budget and emits its
//! receipt.
use crate::live::Clock;
use psyche_outlets::{
    budget::{Charge, Completion, Settle},
    capability::Lane,
    receipt::{LaneReceipt, Outcome, Receipts, Units},
};
use reqwest::{RequestBuilder, header::RETRY_AFTER};
use serde_json::Value;
use std::sync::Arc;

pub(crate) type Hides = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub(crate) struct Attempt {
    pub receipt: LaneReceipt,
    /// The inclusive input count, if the provider reports that instead.
    pub prompt: Option<u64>,
    clock: Arc<dyn Clock>,
    receipts: Receipts,
    permit: Option<Box<dyn Settle>>,
    /// Whether a text has to stay out of the receipt. A provider can repeat a
    /// protected value in any field.
    hides: Hides,
    /// Certain to have cost nothing.
    unsent: bool,
    /// Refused before any work. An explicit bill still counts.
    rejected: bool,
}

impl Attempt {
    pub fn new(
        lane: Lane,
        model: String,
        account: String,
        hides: Hides,
        clock: Arc<dyn Clock>,
        receipts: Receipts,
    ) -> Self {
        Self {
            receipt: LaneReceipt {
                lane,
                requested_model: model,
                resolved_model: None,
                account,
                provider_request_id: None,
                ticket: None,
                input_tokens: None,
                cache_read: None,
                cache_write: None,
                output_tokens: None,
                units: Vec::new(),
                cost_usd: None,
                sent_ms: clock.now().0,
                ended_ms: 0,
                outcome: Outcome::Cancelled,
            },
            prompt: None,
            clock,
            receipts,
            permit: None,
            hides,
            unsent: false,
            rejected: false,
        }
    }

    pub fn admitted(mut self, permit: Option<Box<dyn Settle>>) -> Self {
        self.permit = permit;
        self
    }

    pub fn unsent(&mut self) {
        self.unsent = true;
    }

    pub fn rejected(&mut self) {
        self.rejected = true;
    }

    /// An input count for work that produces no billed output.
    pub fn read(&mut self, tokens: &Value) {
        if let Some(tokens) = tokens.as_u64() {
            self.receipt.input_tokens = Some(tokens);
            self.receipt.output_tokens = Some(0);
        }
    }

    pub fn unit(&mut self, name: &str, amount: &Value) {
        if let Some(amount) = super::decimal(amount) {
            self.receipt.units.retain(|unit| unit.name != name);
            self.receipt.units.push(Units {
                name: name.into(),
                amount,
            });
        }
    }
}

/// Whether the provider reported work in this unit.
fn sold(units: &Units) -> bool {
    units.amount.parse::<f64>().is_ok_and(|amount| amount > 0.0)
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.receipt.ended_ms = self.clock.now().0;
        let (receipt, hides) = (&mut self.receipt, &self.hides);
        for text in [
            &mut receipt.resolved_model,
            &mut receipt.provider_request_id,
            &mut receipt.cost_usd,
        ] {
            if text.as_ref().is_some_and(|text| hides(text)) {
                *text = None;
            }
        }
        receipt.units.retain(|unit| !hides(&unit.amount));
        if let Some(permit) = self.permit.take() {
            let cost = self.receipt.cost_usd.as_deref();
            let mut charge = Charge::measured(&self.receipt.usage(), self.prompt, cost);
            if self.unsent {
                charge = Charge {
                    cost_micros: Some(0),
                    ..Charge::default()
                };
            } else if self.rejected && charge.tokens == 0 && !self.receipt.units.iter().any(sold) {
                // An unknown cost would close a budget with a dollar limit.
                charge.incomplete = false;
                charge.cost_micros.get_or_insert(0);
            }
            permit.settle(
                charge,
                match self.receipt.outcome {
                    Outcome::Completed => Completion::Completed,
                    Outcome::Cancelled => Completion::Interrupted,
                    Outcome::Refused | Outcome::Failed | Outcome::Unknown => Completion::Failed,
                },
            );
        }
        (self.receipts)(self.receipt.clone());
    }
}

pub(crate) struct Reply {
    pub status: u16,
    pub retry: Option<String>,
    /// The provider's name for this request.
    pub id: Option<String>,
    pub bytes: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or_default()
    }
}

pub(crate) enum Lost {
    /// No connection was made, so the provider never saw the request.
    Unsent,
    /// The request may have arrived.
    Unknown,
}

/// Send once and read at most `limit` bytes.
pub(crate) async fn fetch(request: RequestBuilder, limit: usize) -> Result<Reply, Lost> {
    let mut response = request.send().await.map_err(|error| {
        if error.is_connect() || error.is_builder() {
            Lost::Unsent
        } else {
            Lost::Unknown
        }
    })?;
    let header = |name: &str| {
        let value = response.headers().get(name)?.to_str().ok()?;
        (value.len() <= 200).then(|| value.to_owned())
    };
    let id = ["x-request-id", "request-id", "x-goog-request-id"]
        .into_iter()
        .find_map(header)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()));
    let mut reply = Reply {
        status: response.status().as_u16(),
        retry: header(RETRY_AFTER.as_str()),
        id,
        bytes: Vec::new(),
    };
    let failed = !(200..300).contains(&reply.status);
    loop {
        match response.chunk().await {
            Ok(Some(part)) if reply.bytes.len() + part.len() <= limit => {
                reply.bytes.extend_from_slice(&part);
            }
            Ok(None) => return Ok(reply),
            // The status alone already says that nothing was made.
            _ if failed => return Ok(reply),
            _ => return Err(Lost::Unknown),
        }
    }
}
