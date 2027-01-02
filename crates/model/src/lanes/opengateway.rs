// SPDX-License-Identifier: AGPL-3.0-only
//! Korean embeddings of Sionic AI behind OpenGateway. It is an accessory: a
//! host that has no key, or gets no answer, searches as it did before.
use super::{
    Attempt, EmbedProtocol, Fault, Lost, RemoteEmbed, Route, Settings, address, fault, fetch,
    refused_unbilled,
};
use crate::{
    Clock,
    stencil::{Rest, answers_for, headers, meaning},
};
use psys_outlets::{
    BoxFuture, Cancel, Embed, PortError, Use,
    capability::Lane,
    receipt::{Outcome, Receipts},
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

const ORIGIN: &str = "https://apis.opengateway.ai";
const MODEL: &str = "sionic-ai/comsat-embed-ko-8b-preview";
/// The sizes that the service offers. The smaller one takes half the room, and
/// pgvector could still index it as `halfvec`, which ends at 4,000.
const SIZES: [usize; 2] = [2048, 4096];
/// The label of the key in receipts.
const ACCOUNT: &str = "opengateway";

/// What the publisher puts before a question. Stored text has no prefix.
const QUESTION: &str =
    "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:";
/// The model reads 8,192 tokens, and a token holds at least one byte. The start
/// of a longer text stands for all of it, as with the local models.
const TEXT: usize = 8000;
const TEXTS: usize = 64;
const BYTES: usize = 128 << 10;
const MAX_REPLY: usize = 64 << 20;

/// A lookup gives the vector of its question half a second.
const QUICK: Duration = Duration::from_millis(450);
const CHECK: Duration = Duration::from_secs(3);
const BULK: Duration = Duration::from_secs(30);
/// One slow question does not mean that the service is down.
const BREATH: Duration = Duration::from_secs(15);

/// What a host chooses. It has no `Debug`, because it holds the key.
pub struct OpenGatewaySettings {
    /// The key itself, a `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference.
    pub key: String,
    /// Another server, with or without a final `/v1`.
    pub url: Option<String>,
    pub model: Option<String>,
    /// 2,048 or 4,096.
    pub dims: Option<usize>,
}

/// It has no `Debug`, because it holds the key. Clones share what the service
/// asked of an earlier one.
#[derive(Clone)]
pub struct OpenGateway {
    wire: RemoteEmbed,
    rest: Rest,
    answered: Arc<AtomicBool>,
}

impl OpenGateway {
    /// Reads the key once and sends nothing.
    ///
    /// # Errors
    /// Names the setting that cannot be used, never its value.
    pub fn open(
        settings: OpenGatewaySettings,
        clock: Arc<dyn Clock>,
        receipts: Receipts,
    ) -> Result<Self, PortError> {
        let invalid = |why: &str| PortError(why.into());
        let dims = settings.dims.unwrap_or(SIZES[0]);
        if !SIZES.contains(&dims) {
            return Err(invalid("the vector size is neither 2048 nor 4096"));
        }
        let url = settings.url.unwrap_or_else(|| ORIGIN.into());
        address(&url).ok_or_else(|| invalid("the address is not safe"))?;
        let key = super::secret(&settings.key).map_err(|_| invalid("the key is not usable"))?;
        let settings = Settings {
            url,
            key: Some(key),
            account: ACCOUNT.into(),
            model: settings.model.unwrap_or_else(|| MODEL.into()),
        };
        let route = Route::open(&settings, clock, receipts)
            .map_err(|_| invalid("the model name is not usable"))?;
        Ok(Self {
            wire: RemoteEmbed::new(route, EmbedProtocol::OpenAi, dims),
            rest: Rest::default(),
            answered: Arc::default(),
        })
    }

    /// The same service with its receipts going elsewhere, such as to the
    /// session that asks. Both still share what the service asked for.
    #[must_use]
    pub fn reporting(&self, receipts: Receipts) -> Self {
        let mut service = self.clone();
        service.wire.route.receipts = receipts;
        service
    }

    /// The key itself, for a host that has to mask it.
    #[must_use]
    pub fn hidden(&self) -> &str {
        self.wire.route.key.as_deref().unwrap_or_default()
    }

    /// Whether the service answers now. It asks with one word unless an earlier
    /// answer or failure already tells.
    ///
    /// # Errors
    /// Says why there is no answer, in fixed words.
    pub async fn ready(&self) -> Result<(), PortError> {
        if !self.rest.resting() && self.answered.load(Relaxed) {
            return Ok(());
        }
        let word = ["ready".to_owned()];
        self.vectors(&word, Use::Stored, CHECK, &Cancel::default())
            .await?;
        Ok(())
    }

    fn prepared(&self, text: &str, purpose: Use) -> String {
        let prefix = match purpose {
            Use::Asked if self.wire.route.model == MODEL => QUESTION,
            _ => "",
        };
        let end = text.floor_char_boundary(TEXT - prefix.len());
        format!("{prefix}{}", &text[..end])
    }

    async fn vectors(
        &self,
        texts: &[String],
        purpose: Use,
        wait: Duration,
        cancel: &Cancel,
    ) -> Result<Vec<Vec<f32>>, Fault> {
        let texts: Vec<_> = texts.iter().map(|t| self.prepared(t, purpose)).collect();
        let mut vectors = Vec::with_capacity(texts.len());
        let mut left = &texts[..];
        while !left.is_empty() {
            let (part, later) = left.split_at(Self::fitting(left));
            vectors.extend(self.send(part, purpose, wait, cancel).await?);
            left = later;
        }
        Ok(vectors)
    }

    /// How many of these texts go into the next request.
    fn fitting(texts: &[String]) -> usize {
        let mut bytes = 0;
        let fits = |text: &&String| {
            bytes += text.len();
            bytes <= BYTES
        };
        texts.iter().take(TEXTS).take_while(fits).count()
    }

    async fn send(
        &self,
        part: &[String],
        purpose: Use,
        wait: Duration,
        cancel: &Cancel,
    ) -> Result<Vec<Vec<f32>>, Fault> {
        if cancel.is_cancelled() {
            return Err(Fault::Cancelled);
        }
        if self.rest.resting() {
            return Err(Fault::Later);
        }
        let route = &self.wire.route;
        let request = route
            .bearer(route.client.post(route.path(&self.wire.path())))
            .headers(headers("application/json"))
            .header("content-type", "application/json")
            .body(self.wire.body(part, purpose).to_string());
        let mut attempt = route.begin(Lane::Embed)?;
        let reply = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Fault::Cancelled),
            reply = tokio::time::timeout(wait, fetch(request, MAX_REPLY)) => reply,
        };
        attempt.receipt.outcome = Outcome::Failed;
        let reply = match reply {
            Ok(Ok(reply)) => reply,
            lost => {
                let why = match &lost {
                    Err(_) => "The provider did not answer in time",
                    Ok(Err(Lost::Unsent)) => "No connection was made",
                    _ => "The connection broke",
                };
                attempt.receipt.error = Some(why.into());
                if matches!(lost, Ok(Err(Lost::Unsent))) {
                    attempt.unsent();
                } else {
                    attempt.receipt.outcome = Outcome::Unknown;
                }
                let slow = lost.is_err() && wait == QUICK;
                return Err(self.failed(Fault::Later, None, slow.then_some(BREATH)));
            }
        };
        attempt.receipt.provider_request_id = reply.id.clone();
        if !(200..300).contains(&reply.status) {
            if refused_unbilled(reply.status) {
                attempt.rejected();
            } else {
                attempt.receipt.outcome = Outcome::Unknown;
            }
            let status = meaning(reply.status, &reply.bytes);
            let fault = fault(&reply);
            attempt.receipt.status = Some(reply.status);
            attempt.receipt.error = Some(fault.why().into());
            return Err(self.failed(fault, Some(status), reply.wait));
        }
        let vectors = match self.read(&mut attempt, &reply, part.len()) {
            Ok(vectors) => vectors,
            Err(fault) => {
                attempt.receipt.status = Some(reply.status);
                attempt.receipt.error = Some(fault.why().into());
                return Err(self.failed(fault, Some(reply.status), None));
            }
        };
        attempt.receipt.outcome = Outcome::Completed;
        self.answered.store(true, Relaxed);
        Ok(vectors)
    }

    fn read(
        &self,
        attempt: &mut Attempt,
        reply: &super::Reply,
        count: usize,
    ) -> Result<Vec<Vec<f32>>, Fault> {
        let mut body = reply.json();
        self.wire.bill(attempt, &body);
        // The service may leave out the name of the maker.
        let model = &self.wire.route.model;
        if body["model"]
            .as_str()
            .is_some_and(|name| answers_for(model, name))
        {
            body["model"] = json!(model);
        }
        self.wire.read(attempt, &body, count)
    }

    fn failed(&self, fault: Fault, status: Option<u16>, wait: Option<Duration>) -> Fault {
        self.rest.after(status, wait);
        self.answered.store(false, Relaxed);
        fault
    }
}

impl Embed for OpenGateway {
    fn name(&self) -> &str {
        self.wire.name()
    }

    fn dims(&self) -> usize {
        self.wire.dims()
    }

    fn floor(&self) -> Option<f32> {
        self.wire.floor()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        let question = purpose == Use::Asked && texts.len() == 1;
        let wait = if question { QUICK } else { BULK };
        Box::pin(async move { Ok(self.vectors(texts, purpose, wait, cancel).await?) })
    }

    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        cancel: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async move {
            let texts: Vec<_> = texts
                .iter()
                .map(|t| self.prepared(t, Use::Stored))
                .collect();
            let (mut from, mut failed) = (0, None);
            while from < texts.len() {
                let part = &texts[from..];
                let part = &part[..Self::fitting(part)];
                match self.send(part, Use::Stored, BULK, cancel).await {
                    Ok(vectors) => {
                        for (place, vector) in (from..).zip(vectors) {
                            ready(place, vector);
                        }
                    }
                    Err(Fault::Cancelled) => return Err(Fault::Cancelled.into()),
                    // The service can refuse one part for what it says. After
                    // any other failure it rests, and the later parts are not sent.
                    Err(fault) => failed = failed.or(Some(fault)),
                }
                from += part.len();
            }
            failed.map_or(Ok(()), |fault| Err(fault.into()))
        })
    }
}
