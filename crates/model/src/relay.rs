// SPDX-License-Identifier: AGPL-3.0-only
//! The contract between a hub and its workers: JSON over HTTP, and one server
//! sent event stream for each attempt. Nothing here opens a connection.
//!
//! | Request | Answer |
//! | --- | --- |
//! | `GET /riya/v1/routes` | [`Routes`] this token may use |
//! | `POST /riya/v1/attempts` | [`Event`]s of one [`Attempt`] |
//! | `GET /riya/v1/attempts/{id}` | The attempt's [`Record`] |
//! | `DELETE /riya/v1/attempts/{id}` | Stops it, then its [`Record`] |
//!
//! A stream that closes without [`Event::Receipt`] has an uncertain outcome.
use psys_outlets::wire::Dialect;
use psys_types::{
    Block, BudgetStop, CHATGPT_STATE, Format, HttpFailure, Json, ModelError, Piece, Request, Stop,
    Usage,
};
use serde::{Deserialize, Serialize};

pub use crate::live::{HubConnection, Lent};

pub const ROUTES: &str = "/riya/v1/routes";
pub const ATTEMPTS: &str = "/riya/v1/attempts";
/// A stream says something at least this often, in seconds.
pub const PING_SECONDS: u64 = 15;
/// How long a worker waits before it asks a busy hub again.
pub const BUSY_MS: u64 = 1000;

/// The recorded request form of a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Form {
    #[serde(rename = "anthropic-messages")]
    Messages,
    #[serde(rename = "openai-responses")]
    Responses,
}

impl From<Format> for Form {
    fn from(format: Format) -> Self {
        match format {
            Format::Messages => Self::Messages,
            Format::Responses => Self::Responses,
        }
    }
}

impl From<Form> for Format {
    fn from(form: Form) -> Self {
        match form {
            Form::Messages => Self::Messages,
            Form::Responses => Self::Responses,
        }
    }
}

/// Who reads the encoded request behind the hub. The worker encodes for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reader {
    Direct,
    Client,
    /// Names the owner of opaque reasoning. It is a digest, never an address.
    Chat(String),
    ChatGpt,
}

impl Reader {
    /// Run `encode` for this reader. ChatGPT reasoning belongs to the account
    /// that wrote it, which the last such block of the conversation names. The
    /// hub readdresses the request if another account answers.
    pub(crate) fn dialect<T>(&self, request: &Request, encode: impl FnOnce(Dialect) -> T) -> T {
        const NOBODY: &str = "0000000000000000";
        match self {
            Self::Direct => encode(Dialect::Direct),
            Self::Client => encode(Dialect::Client),
            Self::Chat(scope) => encode(Dialect::Chat(scope)),
            Self::ChatGpt => {
                let blocks = request.messages.iter().rev().flat_map(|m| m.blocks.iter());
                let tag = blocks.filter_map(|block| match block {
                    Block::Opaque { provider, .. } => provider.strip_prefix(CHATGPT_STATE),
                    _ => None,
                });
                encode(Dialect::ChatGpt(tag.into_iter().next().unwrap_or(NOBODY)))
            }
        }
    }
}

/// One route that a worker's token may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub name: String,
    pub format: Form,
    pub reader: Reader,
    /// Public labels in the order in which they are tried.
    pub accounts: Vec<String>,
    pub models: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routes {
    pub routes: Vec<Route>,
}

/// One request that the hub sends at most once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// Chosen by the worker. A second attempt with the same ID is refused.
    pub attempt_id: String,
    /// Keeps the conversation on one account. A digest, never its text.
    pub conversation: String,
    pub route: String,
    pub format: Form,
    /// Who answered last, for a hub that restarted since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_account: Option<String>,
    pub bytes: String,
    /// The request without cache marks, if that differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain: Option<String>,
    pub ends: Vec<usize>,
    pub marks: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// The hub recorded the attempt and is about to send it.
    Open(String),
    Piece(PieceData),
    Ping,
    Error(ErrorData),
    /// Always the last event.
    Receipt(Box<Record>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    /// The whole answer reached the hub.
    Completed,
    Failed,
    /// Stopped before its end. The provider may have used tokens.
    Interrupted,
    /// The hub went away while the attempt ran. Nobody knows how it ended.
    Unknown,
}

/// What the hub knows about one attempt. It holds public labels and counts,
/// never a prompt, an answer, a token or a key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub attempt_id: String,
    pub worker: String,
    pub run: String,
    pub route: String,
    pub model: String,
    pub format: Form,
    pub account: Option<String>,
    pub state: State,
    /// The provider declined the request before producing output.
    pub rejected: bool,
    /// Part of an answer arrived from the provider.
    pub began: bool,
    pub sent_ms: u64,
    pub first_piece_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    pub usage: UsageData,
    /// Every prompt token, if the provider reported one inclusive count.
    pub prompt_tokens: Option<u64>,
    pub cost_usd: Option<String>,
    pub thinking: ThinkingData,
    /// The tokens this attempt counts for. They are the reported ones. If the
    /// token has a cap, they are the reservation while the attempt runs and for
    /// as long as its usage is unknown.
    pub charged_tokens: u64,
    pub error: Option<ErrorData>,
}

/// Signs of thinking that the pieces do not carry. A probe needs them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingData {
    /// The provider's own count.
    pub tokens: Option<u64>,
    /// Thinking arrived in a form that is not recorded.
    pub seen: bool,
}

/// What a measurement leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extra {
    /// The whole prompt, which a provider can report without its parts.
    pub prompt_tokens: Option<u64>,
    pub thinking: ThinkingData,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceData {
    Text(String),
    Block(BlockData),
    Usage(UsageData),
    End(StopData),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockData {
    Text(String),
    Image {
        mime: String,
        base64: String,
    },
    Call {
        item_id: Option<String>,
        id: String,
        tool: String,
        /// The argument text exactly as the model wrote it.
        args: String,
    },
    Result {
        id: String,
        text: String,
        error: bool,
    },
    Opaque {
        model: String,
        provider: String,
        raw: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopData {
    Done,
    Calls,
    CutOff,
    Refused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageData {
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    pub model: Option<String>,
    pub account: Option<String>,
    pub failure: Option<FailureData>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureData {
    pub status: u16,
    pub retry_after_ms: Option<u64>,
    pub declined: bool,
}

/// RIYA's own error texts. They never carry what a provider wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorData {
    /// Nothing was sent, because every allowed place is taken.
    Busy,
    Later {
        after_ms: Option<u64>,
    },
    TooLong,
    Malformed(String),
    PolicyBlock,
    Refused(String),
    Fatal(String),
    Cancelled,
}

/// Why the hub turned a request away before sending anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The token is missing, unknown, expired or revoked.
    Unauthorized,
    /// Browsers have no business here.
    Origin,
    RouteNotAllowed,
    ModelNotAllowed,
    Budget,
    Busy,
    /// This ID was used before. The answer carries the earlier record.
    Duplicate,
    Invalid,
    TooLarge,
    NotFound,
    /// The hub is stopping, or cannot write its ledger.
    Unavailable,
}

impl Refusal {
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::Unauthorized => 401,
            Self::Origin | Self::RouteNotAllowed | Self::ModelNotAllowed | Self::Budget => 403,
            Self::NotFound => 404,
            Self::Duplicate => 409,
            Self::TooLarge => 413,
            Self::Invalid => 422,
            Self::Busy => 429,
            Self::Unavailable => 503,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub error: Refusal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<Record>>,
}

impl From<Piece> for PieceData {
    fn from(piece: Piece) -> Self {
        match piece {
            Piece::Text(text) => Self::Text(text),
            Piece::Block(block) => Self::Block(block.into()),
            Piece::Usage(usage) => Self::Usage(usage.into()),
            Piece::End(stop) => Self::End(match stop {
                Stop::Done => StopData::Done,
                Stop::Calls => StopData::Calls,
                Stop::CutOff => StopData::CutOff,
                Stop::Refused => StopData::Refused,
            }),
        }
    }
}

impl From<PieceData> for Piece {
    fn from(piece: PieceData) -> Self {
        match piece {
            PieceData::Text(text) => Self::Text(text),
            PieceData::Block(block) => Self::Block(block.into()),
            PieceData::Usage(usage) => Self::Usage(usage.into()),
            PieceData::End(stop) => Self::End(match stop {
                StopData::Done => Stop::Done,
                StopData::Calls => Stop::Calls,
                StopData::CutOff => Stop::CutOff,
                StopData::Refused => Stop::Refused,
            }),
        }
    }
}

impl From<Block> for BlockData {
    fn from(block: Block) -> Self {
        match block {
            Block::Text(text) => Self::Text(text),
            Block::Media { file, data } => Self::Image {
                mime: file.mime,
                base64: data.as_deref().unwrap_or_default().to_owned(),
            },
            Block::Call {
                item_id,
                id,
                tool,
                args,
            } => Self::Call {
                item_id,
                id,
                tool,
                args: args.0,
            },
            Block::Result { id, text, error } => Self::Result { id, text, error },
            Block::Opaque {
                model,
                provider,
                raw,
            } => Self::Opaque {
                model,
                provider,
                raw: raw.0,
            },
        }
    }
}

impl From<BlockData> for Block {
    fn from(block: BlockData) -> Self {
        match block {
            BlockData::Text(text) => Self::Text(text),
            BlockData::Image { mime, base64 } => Self::inline_image(mime, base64),
            BlockData::Call {
                item_id,
                id,
                tool,
                args,
            } => Self::Call {
                item_id,
                id,
                tool,
                args: Json(args),
            },
            BlockData::Result { id, text, error } => Self::Result { id, text, error },
            BlockData::Opaque {
                model,
                provider,
                raw,
            } => Self::Opaque {
                model,
                provider,
                raw: Json(raw),
            },
        }
    }
}

impl From<Usage> for UsageData {
    fn from(usage: Usage) -> Self {
        Self {
            input: usage.input,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            output: usage.output,
            model: usage.model,
            account: usage.account,
            failure: usage.failure.map(|failure| FailureData {
                status: failure.status,
                retry_after_ms: failure.retry_after_ms,
                declined: failure.declined,
            }),
        }
    }
}

impl From<UsageData> for Usage {
    fn from(usage: UsageData) -> Self {
        Self {
            route: None,
            input: usage.input,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            output: usage.output,
            model: usage.model,
            account: usage.account,
            failure: usage.failure.map(|failure| HttpFailure {
                status: failure.status,
                retry_after_ms: failure.retry_after_ms,
                declined: failure.declined,
            }),
        }
    }
}

impl From<&ModelError> for ErrorData {
    fn from(error: &ModelError) -> Self {
        match error {
            ModelError::BudgetDeferred(BudgetStop::Busy) => Self::Busy,
            ModelError::BudgetDeferred(_) => Self::Later { after_ms: None },
            ModelError::Later { after_ms } => Self::Later {
                after_ms: *after_ms,
            },
            ModelError::TooLong => Self::TooLong,
            ModelError::MalformedStream(text) => Self::Malformed((*text).to_owned()),
            ModelError::LocalPolicyBlock => Self::PolicyBlock,
            ModelError::Refused(text) => Self::Refused(text.clone()),
            ModelError::Fatal(text) => Self::Fatal(text.clone()),
            ModelError::Cancelled => Self::Cancelled,
        }
    }
}

impl From<ErrorData> for ModelError {
    fn from(error: ErrorData) -> Self {
        match error {
            // The hub sent nothing, so asking again soon is safe.
            ErrorData::Busy => Self::Later {
                after_ms: Some(BUSY_MS),
            },
            ErrorData::Later { after_ms } => Self::Later { after_ms },
            ErrorData::TooLong => Self::TooLong,
            ErrorData::Malformed(text) => Self::MalformedStream(
                crate::live::recorded_diagnostic(&text).unwrap_or("Invalid model stream"),
            ),
            ErrorData::PolicyBlock => Self::LocalPolicyBlock,
            ErrorData::Refused(text) => Self::Refused(text),
            ErrorData::Fatal(text) => Self::Fatal(text),
            ErrorData::Cancelled => Self::Cancelled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_piece_and_error_survives_the_wire_unchanged() {
        let usage = Usage {
            input: Some(3),
            cache_read: Some(0),
            output: Some(u64::MAX),
            model: Some("m".into()),
            account: Some("work".into()),
            failure: Some(HttpFailure {
                status: 503,
                retry_after_ms: Some(7),
                declined: true,
            }),
            ..Usage::default()
        };
        let pieces = [
            Piece::Text("봄\n\n data: x".into()),
            Piece::Block(Block::Call {
                item_id: None,
                id: "1".into(),
                tool: "read".into(),
                args: Json(r#"{"n":1.0,"a": 2}"#.into()),
            }),
            Piece::Block(Block::Opaque {
                model: "m".into(),
                provider: "chatgpt-1".into(),
                raw: Json(r#"{"type":"reasoning"}"#.into()),
            }),
            Piece::Usage(usage),
            Piece::End(Stop::Refused),
        ];
        for piece in pieces {
            let event = Event::Piece(piece.clone().into());
            let text = serde_json::to_string(&event).unwrap();
            assert!(!text.contains('\n'));
            let Ok(Event::Piece(read)) = serde_json::from_str(&text) else {
                panic!("{text}");
            };
            assert_eq!(Piece::from(read), piece);
        }
        for error in [
            ModelError::Later { after_ms: Some(9) },
            ModelError::TooLong,
            ModelError::MalformedStream("Invalid model stream"),
            ModelError::Refused("Unknown model".into()),
            ModelError::Fatal("Model access unavailable".into()),
        ] {
            let text = serde_json::to_string(&ErrorData::from(&error)).unwrap();
            let read: ErrorData = serde_json::from_str(&text).unwrap();
            assert_eq!(ModelError::from(read), error);
        }
    }
}
