// SPDX-License-Identifier: AGPL-3.0-only
//! Embedding, reranking and image requests over HTTP. One call to a provider
//! makes one attempt and always leaves one receipt.
mod attempt;
mod embed;
mod image;
mod jobs;
mod opengateway;
mod rerank;
mod route;
mod spotlight;

pub(crate) use attempt::{Attempt, Lost, Reply, fetch};
pub use embed::{EmbedProtocol, RemoteEmbed};
pub use image::{ImageGateway, ImageProtocol};
pub use jobs::FileJobs;
pub use opengateway::{OpenGateway, OpenGatewaySettings};
pub use rerank::{RemoteRerank, RerankProtocol};
pub use route::{Route, Settings};
pub(crate) use route::{address, key_header, secret};
pub use spotlight::Spotlight;

use psys_outlets::{PortError, budget::Deferred, capability::Trouble};

/// Why a request without an open ticket has no answer. The texts are fixed, so
/// that nothing from a provider reaches a log.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Fault {
    Invalid(&'static str),
    Deferred(Deferred),
    Cancelled,
    Access,
    Rejected,
    Later,
    WrongModel,
    Broken,
}

impl Fault {
    /// What went wrong, in words that hold nothing of the request.
    pub(crate) const fn why(&self) -> &'static str {
        match self {
            Self::Invalid(why) => why,
            Self::Deferred(_) => "The budget is closed",
            Self::Cancelled => "The request was cancelled",
            Self::Access => "The provider refused the account",
            Self::Rejected => "The provider refused the request",
            Self::Later => "The provider is not available",
            Self::WrongModel => "A different model answered",
            Self::Broken => "The provider returned an invalid answer",
        }
    }
}

impl From<Fault> for PortError {
    fn from(fault: Fault) -> Self {
        Self(fault.why().into())
    }
}

impl From<Fault> for Trouble {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Invalid(_) | Fault::Rejected => Self::Refused,
            Fault::Cancelled => Self::Cancelled,
            _ => Self::Inconclusive,
        }
    }
}

/// Whether this status means that the provider did no work. After a timeout or
/// a fault of a server it may have.
pub(crate) fn refused_unbilled(status: u16) -> bool {
    (400..500).contains(&status) && status != 408
}

/// What a failed HTTP status means.
pub(crate) fn fault(reply: &Reply) -> Fault {
    let body = reply.json();
    let message = [&body["error"]["message"], &body["message"]]
        .into_iter()
        .find_map(|text| text.as_str())
        .unwrap_or_default();
    // Gemini reports a bad key as an invalid request.
    if message.to_ascii_lowercase().contains("api key") {
        return Fault::Access;
    }
    match crate::live::classify(reply.status, &body, reply.retry.as_deref()) {
        psys_types::ModelError::Later { .. } => Fault::Later,
        psys_types::ModelError::Refused(_) | psys_types::ModelError::TooLong => Fault::Rejected,
        _ if matches!(reply.status, 400 | 404 | 413 | 422) => Fault::Rejected,
        _ if matches!(reply.status, 401..=403) => Fault::Access,
        _ => Fault::Later,
    }
}

/// A provider's own decimal text for a count or an amount.
pub(crate) fn decimal(value: &serde_json::Value) -> Option<String> {
    let text = match value {
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::String(text) if text.parse::<serde_json::Number>().is_ok() => {
            text.clone()
        }
        _ => return None,
    };
    (!text.starts_with('-') && text.len() <= 64).then_some(text)
}
