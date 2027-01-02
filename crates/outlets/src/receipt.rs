// SPDX-License-Identifier: AGPL-3.0-only
//! One record per send of an embedding, reranking, decision or image request,
//! or of a web search.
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
    /// The HTTP status of a request that failed, if the provider answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Why a request failed, in fixed words and never in those of the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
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

/// What a shortened result cost and what it spared. Tokens are estimates, and
/// nothing here holds a word of the result.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Fold {
    pub tool: String,
    /// What an unshortened result would have put into the conversation.
    pub before_bytes: u64,
    pub before_tokens: u64,
    /// What it puts there now, without the lines that name the gaps.
    pub after_bytes: u64,
    pub after_tokens: u64,
    /// Bytes left out because an earlier result still shows them.
    pub repeated_bytes: u64,
    /// The result was shown whole all the same, to compare how sessions go on
    /// with and without shortening.
    pub control: bool,
}

/// One event of the shortening of tool results in a session.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Saving {
    Fold(Fold),
    /// The model read a part of a recorded tool result again. Many of these
    /// after few folds mean that too much was left out.
    LookBack {
        bytes: u64,
    },
    /// A service turned the host's key or allowance down, and its part of the
    /// work goes on without it. At most one for each session.
    Refused {
        service: String,
        status: u16,
    },
}

/// The same with its session and time, as a host keeps it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SavingReceipt {
    pub session: String,
    pub at_ms: u64,
    #[serde(flatten)]
    pub saving: Saving,
}

/// Where the events of one session go. It must not block or panic.
pub type Savings = Arc<dyn Fn(Saving) + Send + Sync>;

/// Where a gateway delivers its receipts. It must not block or panic.
pub type Receipts = Arc<dyn Fn(LaneReceipt) + Send + Sync>;
