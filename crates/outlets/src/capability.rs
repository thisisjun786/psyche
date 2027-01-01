// SPDX-License-Identifier: AGPL-3.0-only
//! What a registered model has shown it can do.
//!
//! A [`Subject`] answers short trials. [`judge`] reads the real output and
//! gives each option a [`Verdict`]. A [`Record`] keeps the verdicts, and only
//! verified options may be asked for. Nothing here sends or stores anything.
mod judge;

use crate::{
    BoxFuture, Cancel,
    image::{Frame, ImageRequest},
    judgment::{Judgment, Primitive},
};
pub use judge::judge;
use psys_types::{Json, Request};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, sync::Arc};

/// The kinds of work a model can be registered for.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lane {
    Text,
    Embed,
    Rerank,
    Decision,
    Image,
}

impl Lane {
    pub const ALL: [Self; 5] = [
        Self::Text,
        Self::Embed,
        Self::Rerank,
        Self::Decision,
        Self::Image,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Embed => "embed",
            Self::Rerank => "rerank",
            Self::Decision => "decision",
            Self::Image => "image",
        }
    }

    /// The option every request in this lane depends on, if there is one.
    #[must_use]
    pub const fn base(self) -> Option<Capability> {
        match self {
            Self::Text => Some(Capability::Answer),
            Self::Rerank => Some(Capability::Rank),
            Self::Image => Some(Capability::Generate),
            Self::Embed | Self::Decision => None,
        }
    }
}

/// How requests travel.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RouteKind {
    /// HTTP with an API key.
    Api,
    /// An official command line client.
    Cli,
    /// HTTP with a subscription sign-in.
    SignIn,
    /// Inference inside this process.
    Local,
}

/// One option a request can use. An option belongs to one [`Lane`].
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    Answer,
    ThinkingOff,
    Effort(String),
    /// This exact thinking token budget.
    ThinkingBudget(u32),
    Tools,
    Schema,
    Vision,

    /// Vectors for text that is kept.
    EmbedStored,
    /// Vectors for a query.
    EmbedAsked,
    Dimensions(usize),

    Rank,
    /// Return only this many of the documents.
    Top(usize),

    Noul,
    Choice,
    Score,
    Box,

    Generate,
    Edit,
    Mask,
    References,
    Size {
        width: u32,
        height: u32,
    },
    Aspect {
        width: u32,
        height: u32,
    },
    Quality(String),
    Count(usize),

    /// A setting that has no trial. It is always refused.
    #[serde(skip)]
    Unknown(Lane),
}

impl Capability {
    #[must_use]
    pub const fn lane(&self) -> Lane {
        match self {
            Self::Answer
            | Self::ThinkingOff
            | Self::Effort(_)
            | Self::ThinkingBudget(_)
            | Self::Tools
            | Self::Schema
            | Self::Vision => Lane::Text,
            Self::EmbedStored | Self::EmbedAsked | Self::Dimensions(_) => Lane::Embed,
            Self::Rank | Self::Top(_) => Lane::Rerank,
            Self::Noul | Self::Choice | Self::Score | Self::Box => Lane::Decision,
            Self::Generate
            | Self::Edit
            | Self::Mask
            | Self::References
            | Self::Size { .. }
            | Self::Aspect { .. }
            | Self::Quality(_)
            | Self::Count(_) => Lane::Image,
            Self::Unknown(lane) => *lane,
        }
    }

    /// The option that a judgment question uses.
    #[must_use]
    pub const fn of(primitive: &Primitive) -> Self {
        match primitive {
            Primitive::Noul => Self::Noul,
            Primitive::Choice { .. } => Self::Choice,
            Primitive::Score { .. } => Self::Score,
            Primitive::Box { .. } => Self::Box,
        }
    }

    /// Every option that an image request uses.
    #[must_use]
    pub fn of_image(request: &ImageRequest) -> Vec<Self> {
        let mut options = vec![];
        if request.base.is_some() {
            options.push(Self::Edit);
        }
        if request.mask.is_some() {
            options.push(Self::Mask);
        }
        if !request.references.is_empty() {
            options.push(Self::References);
        }
        match request.frame {
            Frame::Auto => {}
            Frame::Size { width, height } => options.push(Self::Size { width, height }),
            Frame::Aspect { width, height } => options.push(Self::Aspect { width, height }),
        }
        options.extend(request.quality.clone().map(Self::Quality));
        if request.count != 1 {
            options.push(Self::Count(request.count));
        }
        if options.is_empty() {
            options.push(Self::Generate);
        }
        options
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answer => f.write_str("answer"),
            Self::ThinkingOff => f.write_str("thinking off"),
            Self::Effort(level) => write!(f, "thinking effort {level}"),
            Self::ThinkingBudget(tokens) => write!(f, "thinking budget {tokens}"),
            Self::Tools => f.write_str("tools"),
            Self::Schema => f.write_str("structured answer"),
            Self::Vision => f.write_str("image input"),
            Self::EmbedStored => f.write_str("vectors for stored text"),
            Self::EmbedAsked => f.write_str("vectors for a query"),
            Self::Dimensions(n) => write!(f, "{n} dimensions"),
            Self::Rank => f.write_str("rank"),
            Self::Top(n) => write!(f, "top {n}"),
            Self::Noul => f.write_str("yes or no"),
            Self::Choice => f.write_str("choice"),
            Self::Score => f.write_str("score"),
            Self::Box => f.write_str("box"),
            Self::Generate => f.write_str("generate"),
            Self::Edit => f.write_str("edit"),
            Self::Mask => f.write_str("mask"),
            Self::References => f.write_str("several references"),
            Self::Size { width, height } => write!(f, "size {width}x{height}"),
            Self::Aspect { width, height } => write!(f, "aspect {width}:{height}"),
            Self::Quality(name) => write!(f, "quality {name}"),
            Self::Count(n) => write!(f, "{n} images"),
            Self::Unknown(_) => f.write_str("a setting without a probe"),
        }
    }
}

/// Why real output did not prove an option.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    /// The route or provider refused the option.
    Rejected,
    /// Thinking was off, and the answer still came with thinking.
    StillThinking,
    /// An effort or budget was set, and no thinking was seen.
    NoThinking,
    /// The model thought beyond the requested budget.
    OverBudget,
    /// The answer does not say enough to tell whether the option worked.
    Unmeasured,
    /// The output does not show the option.
    WrongOutput,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Never tried, or tried without a usable answer.
    Unverified,
    Verified,
    Failed(Failure),
}

/// A route part that is empty, too long or shaped like an address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidRoute;

impl fmt::Display for InvalidRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "A route needs short public names and an address without credentials or a query",
        )
    }
}
impl std::error::Error for InvalidRoute {}

/// Whether a text can be stored as a public name.
#[must_use]
pub fn public_name(name: &str) -> bool {
    (1..=200).contains(&name.len())
        && !name.contains("://")
        && !name.contains(|c: char| c.is_control() || c.is_whitespace())
}

/// Where a model is reached. It holds no key, account or readable address.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RouteKey {
    pub lane: Lane,
    pub route_kind: RouteKind,
    /// The same model can support different options on another protocol.
    pub api_protocol: String,
    /// A provider's public name, or the digest from [`RouteKey::endpoint`].
    pub provider_or_endpoint: String,
    /// The version of the official client, if one is used and it answered.
    pub client_version: Option<String>,
    pub model_id: String,
}

impl RouteKey {
    /// Name an address by its digest, so that no private address is stored.
    ///
    /// # Errors
    /// Fails if the address could carry a credential.
    pub fn endpoint(url: &str) -> Result<String, InvalidRoute> {
        if url.is_empty() || url.contains(['?', '#', '@']) || url.contains(char::is_whitespace) {
            return Err(InvalidRoute);
        }
        Ok(format!(
            "endpoint:{}",
            digest(url.trim_end_matches('/').as_bytes())
        ))
    }

    /// Whether both reach the same model at the same address in the same way.
    /// Only the version of a client may differ.
    #[must_use]
    pub fn same_place(&self, other: &Self) -> bool {
        (self.lane, self.route_kind) == (other.lane, other.route_kind)
            && self.api_protocol == other.api_protocol
            && self.provider_or_endpoint == other.provider_or_endpoint
            && self.model_id == other.model_id
    }

    /// # Errors
    /// Fails if a part is not a public name.
    pub fn check(&self) -> Result<(), InvalidRoute> {
        let names = [
            Some(&self.api_protocol),
            Some(&self.provider_or_endpoint),
            self.client_version.as_ref(),
            Some(&self.model_id),
        ];
        let valid = names.into_iter().flatten().all(|name| public_name(name));
        valid.then_some(()).ok_or(InvalidRoute)
    }
}

/// A lowercase SHA-256.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

/// A difference between the route that was probed and the one in use.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    ClientVersion,
    Endpoint,
    ApiProtocol,
    Metadata,
}

/// A route together with a digest of what the provider says about the model.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Seen {
    pub route: RouteKey,
    pub metadata: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Tried {
    pub option: Capability,
    pub verdict: Verdict,
}

/// The verdicts of one registered model.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Record {
    /// The host's public name for this registration.
    pub name: String,
    /// What the verdicts were measured on.
    pub probed: Seen,
    /// What the host uses now.
    pub current: Seen,
    /// Counts the probe runs that were started.
    pub runs: u64,
    pub options: Vec<Tried>,
}

impl Record {
    /// What changed since the probe. A stale record still applies: calls
    /// continue on its verdicts until someone asks for another probe.
    #[must_use]
    pub fn stale(&self) -> Vec<Change> {
        let (old, new) = (&self.probed.route, &self.current.route);
        [
            (
                old.client_version != new.client_version,
                Change::ClientVersion,
            ),
            (
                old.provider_or_endpoint != new.provider_or_endpoint,
                Change::Endpoint,
            ),
            (old.api_protocol != new.api_protocol, Change::ApiProtocol),
            (
                self.probed.metadata != self.current.metadata,
                Change::Metadata,
            ),
        ]
        .into_iter()
        .filter_map(|(changed, change)| changed.then_some(change))
        .collect()
    }

    #[must_use]
    pub fn verdict(&self, option: &Capability) -> Verdict {
        self.options
            .iter()
            .find(|tried| tried.option == *option)
            .map_or(Verdict::Unverified, |tried| tried.verdict)
    }

    /// Whether every one of these options, and the lane's base, is verified.
    ///
    /// # Errors
    /// Names the first option that is not.
    pub fn allow(&self, wanted: &[Capability]) -> Result<(), Refusal> {
        let lane = self.current.route.lane;
        for option in lane.base().iter().chain(wanted) {
            let reason = match self.verdict(option) {
                Verdict::Verified => continue,
                Verdict::Unverified => Reason::Unverified,
                Verdict::Failed(failure) => Reason::Failed(failure),
            };
            return Err(Refusal {
                lane,
                option: option.clone(),
                reason,
            });
        }
        Ok(())
    }

    /// Whether a request with only this option would be sent now. Outside the
    /// text lane, verdicts from another address or protocol do not count.
    ///
    /// # Errors
    /// Says why it would not. The option's own result comes before that of the
    /// lane's base.
    pub fn offers(&self, option: &Capability) -> Result<(), Reason> {
        let (probed, current) = (&self.probed.route, &self.current.route);
        if current.lane != Lane::Text && !probed.same_place(current) {
            return Err(Reason::Unverified);
        }
        if let Verdict::Failed(failure) = self.verdict(option) {
            return Err(Reason::Failed(failure));
        }
        self.allow(std::slice::from_ref(option))
            .map_err(|refusal| refusal.reason)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// This model was never registered in this lane.
    Unregistered,
    Unverified,
    Failed(Failure),
}

/// A request that was not sent, because an option is not proven.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Refusal {
    pub lane: Lane,
    pub option: Capability,
    pub reason: Reason,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = match self.reason {
            Reason::Unregistered => "the model is not registered",
            Reason::Unverified => "no probe has verified it",
            Reason::Failed(_) => "its probe failed",
        };
        write!(
            f,
            "Nothing was sent. The {} option \"{}\" is unavailable: {why}",
            self.lane.name(),
            self.option
        )
    }
}
impl std::error::Error for Refusal {}

/// Holds a lane's implementation and gives it out only for verified options.
pub struct Gate<T> {
    inner: T,
    record: Arc<Record>,
}

impl<T> Gate<T> {
    #[must_use]
    pub fn new(inner: T, record: Arc<Record>) -> Self {
        Self { inner, record }
    }

    /// # Errors
    /// Fails if any option is unverified, failed or belongs to another lane.
    pub fn admit(&self, wanted: &[Capability]) -> Result<&T, Refusal> {
        self.record.allow(wanted)?;
        Ok(&self.inner)
    }
}

impl<T: crate::Embed> crate::Embed for Gate<T> {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn dims(&self) -> usize {
        self.inner.dims()
    }
    fn floor(&self) -> Option<f32> {
        self.inner.floor()
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: crate::Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, crate::PortError>> {
        let purpose_option = match purpose {
            crate::Use::Stored => Capability::EmbedStored,
            crate::Use::Asked => Capability::EmbedAsked,
        };
        match self.admit(&[purpose_option, Capability::Dimensions(self.dims())]) {
            Ok(inner) => inner.embed(texts, purpose, cancel),
            Err(refusal) => Box::pin(async move { Err(crate::PortError(refusal.to_string())) }),
        }
    }
    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        cancel: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), crate::PortError>> {
        match self.admit(&[Capability::EmbedStored, Capability::Dimensions(self.dims())]) {
            Ok(inner) => inner.embed_each(texts, cancel, ready),
            Err(refusal) => Box::pin(async move { Err(crate::PortError(refusal.to_string())) }),
        }
    }
}

impl<T: crate::Rerank> crate::Rerank for Gate<T> {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn cap(&self) -> usize {
        self.inner.cap()
    }
    fn reads(&self, query: &str, documents: &[String]) -> bool {
        self.inner.reads(query, documents)
    }
    fn floor(&self) -> Option<f32> {
        self.inner.floor()
    }
    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<crate::Ranked>, crate::PortError>> {
        match self.admit(&[top.map_or(Capability::Rank, Capability::Top)]) {
            Ok(inner) => inner.rerank(query, documents, top, cancel),
            Err(refusal) => Box::pin(async move { Err(crate::PortError(refusal.to_string())) }),
        }
    }
}

/// One small request whose answer is known in advance.
#[derive(Clone, Debug)]
pub enum Trial {
    Text(Box<Request>),
    Embed {
        texts: Vec<String>,
        purpose: crate::Use,
        dimensions: Option<usize>,
    },
    Rerank {
        question: String,
        documents: Vec<String>,
        top: Option<usize>,
    },
    Decision {
        prompt: String,
        primitive: Primitive,
    },
    Image(Box<ImageRequest>),
}

/// What came back, before anyone decides what it proves.
#[derive(Clone, PartialEq, Debug)]
pub enum Output {
    Text(Answered),
    Vectors(Vec<Vec<f32>>),
    /// Document positions with their scores.
    Ranking(Vec<(usize, f32)>),
    Decision(Judgment),
    Images {
        files: Vec<Vec<u8>>,
        /// The quality the provider says it applied.
        quality: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Answered {
    pub text: String,
    pub calls: Vec<(String, Json)>,
    /// Whether any thinking arrived, readable or not.
    pub thinking: bool,
    /// Thinking tokens, if the provider counts them.
    pub thinking_tokens: Option<u64>,
    /// All output tokens, if the provider counts them.
    pub output_tokens: Option<u64>,
}

/// Why a trial has no output.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trouble {
    /// The route or provider refused this request. It would do so again.
    Refused,
    /// A limit, an outage or a broken answer. It proves nothing.
    Inconclusive,
    Cancelled,
}

/// A model under test. It sends exactly one request per trial, with exactly
/// the options of the trial, and reports them as refused if it cannot.
pub trait Subject: Send + Sync {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>>;
}

/// Lets a registry try an embedding model that runs in this process.
pub struct EmbedSubject<'a>(pub &'a dyn crate::Embed);

impl Subject for EmbedSubject<'_> {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            let Trial::Embed {
                texts,
                purpose,
                dimensions,
            } = trial
            else {
                return Err(Trouble::Refused);
            };
            // Its size is fixed.
            if dimensions.is_some_and(|wanted| wanted != self.0.dims()) {
                return Err(Trouble::Refused);
            }
            let vectors = self.0.embed(texts, *purpose, cancel).await;
            vectors
                .map(Output::Vectors)
                .map_err(|_| interrupted(cancel))
        })
    }
}

/// Lets a registry try a reranking model that runs in this process.
pub struct RerankSubject<'a>(pub &'a dyn crate::Rerank);

impl Subject for RerankSubject<'_> {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            let Trial::Rerank {
                question,
                documents,
                top,
            } = trial
            else {
                return Err(Trouble::Refused);
            };
            let ranking = self.0.rerank(question, documents, *top, cancel).await;
            let ranking = ranking.map_err(|_| interrupted(cancel))?;
            let scores = ranking.into_iter().map(|place| (place.index, place.score));
            Ok(Output::Ranking(scores.collect()))
        })
    }
}

fn interrupted(cancel: &Cancel) -> Trouble {
    if cancel.is_cancelled() {
        Trouble::Cancelled
    } else {
        Trouble::Inconclusive
    }
}
