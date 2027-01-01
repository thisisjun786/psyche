// SPDX-License-Identifier: AGPL-3.0-only
//! One record per send of an embedding, reranking, decision or image request.
//! A text request has [`Receipt`](psys_types::Receipt) instead.
use crate::capability::Lane;
use psys_types::Usage;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Completed,
    /// The provider declined, for example because of its content rules.
    Refused,
    Failed,
    /// The caller stopped waiting. The provider may still charge for it.
    Cancelled,
    /// Nobody knows yet whether the provider did the work. An image request
    /// with this outcome can be settled through its ticket.
    Unknown,
}

/// What a provider counts besides tokens, such as searches or credits.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Units {
    pub name: String,
    /// The provider's own decimal text.
    pub amount: String,
}

/// Every send produces exactly one, also if it is refused, cancelled or
/// dropped. It holds no key, prompt, document or result.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LaneReceipt {
    pub lane: Lane,
    pub requested_model: String,
    /// What the provider says answered, if it says so.
    pub resolved_model: Option<String>,
    /// The host's public label for the account, never its key.
    pub account: String,
    pub provider_request_id: Option<String>,
    /// Names an image request that can outlive its send. A later receipt with
    /// the same ticket continues this one. It is not another purchase.
    pub ticket: Option<String>,
    pub input_tokens: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output_tokens: Option<u64>,
    pub units: Vec<Units>,
    /// The provider's own decimal text. Without one the cost is unknown.
    pub cost_usd: Option<String>,
    pub sent_ms: u64,
    pub ended_ms: u64,
    pub outcome: Outcome,
}

impl LaneReceipt {
    /// The token counts in the form that a [`Charge`](crate::budget::Charge)
    /// takes.
    #[must_use]
    pub fn usage(&self) -> Usage {
        Usage {
            route: None,
            input: self.input_tokens,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            output: self.output_tokens,
            model: self.resolved_model.clone(),
            account: Some(self.account.clone()),
            failure: None,
        }
    }
}

/// Where a gateway delivers its receipts. It must not block or panic.
pub type Receipts = Arc<dyn Fn(LaneReceipt) + Send + Sync>;
