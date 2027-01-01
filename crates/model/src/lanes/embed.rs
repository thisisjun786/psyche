// SPDX-License-Identifier: AGPL-3.0-only
//! Vectors from a provider.
use super::{Attempt, Fault, Route, decimal};
use psys_outlets::{
    BoxFuture, Cancel, Embed, PortError, Use,
    capability::{
        Capability, InvalidRoute, Lane, Output, RouteKey, Subject, Trial, Trouble, digest,
    },
    receipt::Outcome,
};
use serde_json::{Value, json};

const MAX_BODY: usize = 64 << 20;

/// How a provider takes texts. Each has its own way to tell stored text from a
/// question, and leaving that out quietly weakens the search.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EmbedProtocol {
    /// OpenAI and compatible servers. It has no setting for the purpose.
    OpenAi,
    /// Cohere v2.
    Cohere,
    Voyage,
    Jina,
    Gemini,
}

impl EmbedProtocol {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai-embeddings",
            Self::Cohere => "cohere-embed-v2",
            Self::Voyage => "voyage-embeddings",
            Self::Jina => "jina-embeddings",
            Self::Gemini => "gemini-batch-embed",
        }
    }

    /// The most texts in one request.
    const fn cap(self) -> usize {
        match self {
            Self::OpenAi => 2048,
            Self::Cohere => 96,
            Self::Voyage => 1000,
            Self::Jina => 512,
            Self::Gemini => 100,
        }
    }
}

/// The least similarity of any model here. Texts that share a topic are well
/// above it. It is low on purpose, since the scale differs between models: one
/// that finds everything alike needs [`RemoteEmbed::with_floor`].
const FLOOR: f32 = 0.2;

/// An embedding model behind an API. Its vectors have length one.
#[derive(Clone)]
pub struct RemoteEmbed {
    pub(super) route: Route,
    protocol: EmbedProtocol,
    dims: usize,
    sized: bool,
    name: String,
    floor: f32,
}

impl RemoteEmbed {
    /// Every answer has to have `dims` numbers, and the provider is asked for
    /// that many.
    #[must_use]
    pub fn new(route: Route, protocol: EmbedProtocol, dims: usize) -> Self {
        let mut embed = Self {
            route,
            protocol,
            dims,
            sized: true,
            name: String::new(),
            floor: FLOOR,
        };
        // The way of telling purposes apart changes the vectors too. Two
        // servers can also use one name for different models.
        let server = digest(embed.route.path(&embed.path()).as_str().as_bytes());
        embed.name = format!(
            "{}/{}@{}",
            protocol.name(),
            embed.route.model,
            &server[..12]
        );
        embed
    }

    /// Use the measured [`Embed::floor`] of this model.
    #[must_use]
    pub const fn with_floor(mut self, floor: f32) -> Self {
        self.floor = floor;
        self
    }

    /// For a model of a fixed size that refuses to be asked for one.
    #[must_use]
    pub const fn fixed_size(mut self) -> Self {
        self.sized = false;
        self
    }

    /// Describe this route for a registration.
    ///
    /// # Errors
    /// Fails if the route cannot be stored without revealing something.
    pub fn route_key(&self) -> Result<RouteKey, InvalidRoute> {
        self.route.route_key(Lane::Embed, self.protocol.name())
    }

    pub(super) fn path(&self) -> String {
        match self.protocol {
            EmbedProtocol::Cohere => "v2/embed".into(),
            EmbedProtocol::Gemini => format!("v1beta/{}:batchEmbedContents", self.gemini()),
            _ => "v1/embeddings".into(),
        }
    }

    fn gemini(&self) -> String {
        let model = &self.route.model;
        format!("models/{}", model.strip_prefix("models/").unwrap_or(model))
    }

    pub(super) fn body(&self, texts: &[String], purpose: Use) -> Value {
        let model = &self.route.model;
        let pick = |stored: &'static str, asked: &'static str| match purpose {
            Use::Stored => stored,
            Use::Asked => asked,
        };
        // A text that is too long has to fail. A vector of its first half
        // would look like any other. Each provider spells that differently.
        let (mut body, size) = match self.protocol {
            EmbedProtocol::OpenAi => (
                json!({"model":model,"input":texts,"encoding_format":"float"}),
                "dimensions",
            ),
            EmbedProtocol::Cohere => (
                json!({
                    "model":model,"texts":texts,"embedding_types":["float"],"truncate":"NONE",
                    "input_type":pick("search_document","search_query"),
                }),
                "output_dimension",
            ),
            EmbedProtocol::Voyage => (
                json!({
                    "model":model,"input":texts,"truncation":false,
                    "input_type":pick("document","query"),
                }),
                "output_dimension",
            ),
            EmbedProtocol::Jina => (
                json!({
                    "model":model,"input":texts,"truncate":false,
                    "embedding_type":"float",
                    "task":pick("retrieval.passage","retrieval.query"),
                }),
                "dimensions",
            ),
            EmbedProtocol::Gemini => {
                let requests: Vec<_> = texts
                    .iter()
                    .map(|text| self.gemini_request(text, purpose))
                    .collect();
                return json!({ "requests": requests });
            }
        };
        if self.sized {
            body[size] = json!(self.dims);
        }
        body
    }

    /// The second generation takes the purpose as text and refuses the setting.
    fn new_gemini(&self) -> bool {
        !self.route.model.ends_with("embedding-001")
    }

    fn gemini_request(&self, text: &str, purpose: Use) -> Value {
        let text = match (self.new_gemini(), purpose) {
            (false, _) => text.to_owned(),
            (true, Use::Asked) => format!("task: search result | query: {text}"),
            (true, Use::Stored) => format!("title: none | text: {text}"),
        };
        let mut request = json!({
            "model":self.gemini(),"content":{"parts":[{"text":text}]},
        });
        if self.sized {
            request["outputDimensionality"] = json!(self.dims);
        }
        if !self.new_gemini() {
            request["taskType"] = json!(match purpose {
                Use::Stored => "RETRIEVAL_DOCUMENT",
                Use::Asked => "RETRIEVAL_QUERY",
            });
        }
        request
    }

    /// Gemini cuts long text without saying so. A token holds at least one
    /// byte, so a text of fewer bytes than the limit is never cut.
    fn fits(&self, text: &str) -> bool {
        let limit = if self.new_gemini() { 8000 } else { 2048 };
        self.protocol != EmbedProtocol::Gemini || text.len() <= limit
    }

    async fn vectors(
        &self,
        texts: &[String],
        purpose: Use,
        cancel: &Cancel,
    ) -> Result<Vec<Vec<f32>>, Fault> {
        let option = match purpose {
            Use::Stored => Capability::EmbedStored,
            Use::Asked => Capability::EmbedAsked,
        };
        let options = [option, Capability::Dimensions(self.dims)];
        self.route
            .permit(Lane::Embed, self.protocol.name(), &options)
            .map_err(Fault::Unproven)?;
        // Nothing is sent if any text cannot be.
        if !texts.iter().all(|text| self.fits(text)) {
            return Err(Fault::Invalid(
                "A text is too long for this embedding model",
            ));
        }
        let mut vectors = Vec::with_capacity(texts.len());
        for part in texts.chunks(self.protocol.cap()) {
            if cancel.is_cancelled() {
                return Err(Fault::Cancelled);
            }
            let body = self.body(part, purpose).to_string();
            let request = self.route.client.post(self.route.path(&self.path()));
            let request = match self.protocol {
                EmbedProtocol::Gemini => self.route.header(request, "x-goog-api-key", ""),
                _ => self.route.bearer(request),
            };
            let request = request
                .header("content-type", "application/json")
                .body(body);
            let mut attempt = self.route.begin(Lane::Embed)?;
            let body = self
                .route
                .ask(
                    &mut attempt,
                    request,
                    MAX_BODY,
                    |attempt, body| self.bill(attempt, body),
                    cancel,
                )
                .await?;
            vectors.extend(self.read(&mut attempt, &body, part.len())?);
            attempt.receipt.outcome = Outcome::Completed;
        }
        Ok(vectors)
    }

    pub(super) fn bill(&self, attempt: &mut Attempt, body: &Value) {
        match self.protocol {
            EmbedProtocol::OpenAi | EmbedProtocol::Voyage | EmbedProtocol::Jina => {
                let usage = &body["usage"];
                attempt.read(&usage["total_tokens"]);
                attempt.read(&usage["prompt_tokens"]);
                attempt.receipt.cost_usd = decimal(&usage["cost"]);
            }
            EmbedProtocol::Cohere => {
                attempt.read(&body["meta"]["billed_units"]["input_tokens"]);
            }
            EmbedProtocol::Gemini => attempt.read(&body["usageMetadata"]["promptTokenCount"]),
        }
    }

    pub(super) fn read(
        &self,
        attempt: &mut Attempt,
        body: &Value,
        count: usize,
    ) -> Result<Vec<Vec<f32>>, Fault> {
        if let Some(model) = body["model"].as_str() {
            // Vectors of another model are worse than none, so no alias passes.
            if model != self.route.model {
                return Err(Fault::WrongModel);
            }
            attempt.receipt.resolved_model = Some(model.into());
        }
        let rows = match self.protocol {
            EmbedProtocol::Cohere => body["embeddings"]["float"].as_array(),
            EmbedProtocol::Gemini => body["embeddings"].as_array(),
            _ => body["data"].as_array(),
        };
        let rows = rows
            .filter(|rows| rows.len() == count)
            .ok_or(Fault::Broken)?;
        let mut vectors = vec![None; count];
        for (place, row) in rows.iter().enumerate() {
            let (place, values) = match self.protocol {
                EmbedProtocol::Cohere => (Some(place), row),
                EmbedProtocol::Gemini => (Some(place), &row["values"]),
                _ => (
                    row["index"].as_u64().and_then(|at| at.try_into().ok()),
                    &row["embedding"],
                ),
            };
            let slot = place.and_then(|place: usize| vectors.get_mut(place));
            let slot = slot.filter(|slot| slot.is_none()).ok_or(Fault::Broken)?;
            *slot = Some(self.vector(values).ok_or(Fault::Broken)?);
        }
        vectors
            .into_iter()
            .map(|v| v.ok_or(Fault::Broken))
            .collect()
    }

    fn vector(&self, values: &Value) -> Option<Vec<f32>> {
        let values: Option<Vec<f64>> = values.as_array()?.iter().map(Value::as_f64).collect();
        let values = values.filter(|values| values.len() == self.dims)?;
        // A shortened vector does not always arrive with length one.
        let length = values.iter().map(|x| x * x).sum::<f64>().sqrt();
        let sound = length.is_finite() && length > 0.0;
        sound.then(|| values.iter().map(|x| (x / length) as f32).collect())
    }
}

impl Embed for RemoteEmbed {
    fn name(&self) -> &str {
        &self.name
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn floor(&self) -> Option<f32> {
        Some(self.floor)
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move { Ok(self.vectors(texts, purpose, cancel).await?) })
    }
}

impl Subject for RemoteEmbed {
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
            let mut subject = self.clone();
            subject.route = self.route.for_trial();
            subject.dims = dimensions.unwrap_or(self.dims);
            let vectors = subject.vectors(texts, *purpose, cancel).await?;
            Ok(Output::Vectors(vectors))
        })
    }
}
