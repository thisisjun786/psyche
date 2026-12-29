// SPDX-License-Identifier: AGPL-3.0-only
//! Document rankings from a provider.
use super::{Attempt, Fault, Route, decimal};
use psyche_outlets::{
    BoxFuture, Cancel, PortError, Ranked, Rerank,
    capability::{Capability, InvalidRoute, Lane, Output, RouteKey, Subject, Trial, Trouble},
    receipt::Outcome,
    rerank::ordered,
};
use serde_json::{Value, json};

const MAX_BODY: usize = 8 << 20;
const CAP: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RerankProtocol {
    /// Cohere v2 and compatible servers. It ranks a long document by its start.
    Cohere,
    Voyage,
}

impl RerankProtocol {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cohere => "cohere-rerank-v2",
            Self::Voyage => "voyage-rerank",
        }
    }
}

/// A reranking model behind an API.
#[derive(Clone)]
pub struct RemoteRerank {
    route: Route,
    protocol: RerankProtocol,
}

impl RemoteRerank {
    #[must_use]
    pub const fn new(route: Route, protocol: RerankProtocol) -> Self {
        Self { route, protocol }
    }

    /// Describe this route for a registration.
    ///
    /// # Errors
    /// Fails if the route cannot be stored without revealing something.
    pub fn route_key(&self) -> Result<RouteKey, InvalidRoute> {
        self.route.route_key(Lane::Rerank, self.protocol.name())
    }

    fn bill(&self, attempt: &mut Attempt, body: &Value) {
        match self.protocol {
            RerankProtocol::Cohere => {
                let units = &body["meta"]["billed_units"];
                attempt.unit("search_units", &units["search_units"]);
                attempt.read(&units["input_tokens"]);
            }
            RerankProtocol::Voyage => attempt.read(&body["usage"]["total_tokens"]),
        }
        attempt.receipt.cost_usd = decimal(&body["usage"]["cost"]);
    }

    async fn ranking(
        &self,
        query: &str,
        documents: &[String],
        top: Option<usize>,
        cancel: &Cancel,
    ) -> Result<Vec<Ranked>, Fault> {
        self.route
            .permit(
                Lane::Rerank,
                self.protocol.name(),
                &[top.map_or(Capability::Rank, Capability::Top)],
            )
            .map_err(Fault::Unproven)?;
        if documents.is_empty() {
            return Ok(vec![]);
        }
        // Scores of two requests do not mix, so a longer list cannot be split.
        if documents.len() > CAP || top == Some(0) {
            return Err(Fault::Invalid("The number of documents is out of range"));
        }
        let texts = [&[query.to_owned()], documents].concat();
        let texts = self.route.clean_all(&texts)?;
        let (query, documents) = (&texts[0], &texts[1..]);
        let count = top.unwrap_or(documents.len()).min(documents.len());
        let mut body = json!({"model":self.route.model,"query":query,"documents":documents});
        let path = match self.protocol {
            RerankProtocol::Cohere => {
                body["top_n"] = json!(count);
                "v2/rerank"
            }
            RerankProtocol::Voyage => {
                body["top_k"] = json!(count);
                body["truncation"] = json!(false);
                "v1/rerank"
            }
        };
        let body = self.route.body(&body)?;
        if cancel.is_cancelled() {
            return Err(Fault::Cancelled);
        }
        let request = self
            .route
            .bearer(self.route.client.post(self.route.path(path)));
        let request = request
            .header("content-type", "application/json")
            .body(body);
        let mut attempt = self.route.begin(Lane::Rerank)?;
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
        let rows = match self.protocol {
            RerankProtocol::Cohere => {
                if let Some(id) = body["id"].as_str().filter(|id| id.len() <= 200) {
                    attempt.receipt.provider_request_id = Some(id.into());
                }
                &body["results"]
            }
            RerankProtocol::Voyage => &body["data"],
        };
        if let Some(model) = body["model"].as_str() {
            if model != self.route.model {
                return Err(Fault::WrongModel);
            }
            attempt.receipt.resolved_model = Some(model.into());
        }
        let place = |row: &Value| {
            Some(Ranked {
                index: row["index"].as_u64()?.try_into().ok()?,
                score: row["relevance_score"].as_f64()? as f32,
            })
        };
        let rows: Option<Vec<_>> = rows
            .as_array()
            .ok_or(Fault::Broken)?
            .iter()
            .map(place)
            .collect();
        let ranking = ordered(rows.ok_or(Fault::Broken)?, documents.len(), Some(count))
            .map_err(|_| Fault::Broken)?;
        attempt.receipt.outcome = Outcome::Completed;
        Ok(ranking)
    }
}

impl Rerank for RemoteRerank {
    fn name(&self) -> &str {
        &self.route.model
    }

    fn cap(&self) -> usize {
        CAP
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        Box::pin(async move { Ok(self.ranking(query, documents, top, cancel).await?) })
    }
}

impl Subject for RemoteRerank {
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
            let subject = Self::new(self.route.for_trial(), self.protocol);
            let ranking = subject.ranking(question, documents, *top, cancel).await?;
            let scores = ranking.into_iter().map(|place| (place.index, place.score));
            Ok(Output::Ranking(scores.collect()))
        })
    }

    fn reveals(&self, text: &str) -> bool {
        self.route.reveals(text)
    }
}
