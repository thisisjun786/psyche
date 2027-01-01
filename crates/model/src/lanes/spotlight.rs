// SPDX-License-Identifier: AGPL-3.0-only
//! Scores for the lines of a long text from Stencil Spotlight. Every failure
//! ends as "nothing learned" and never as an error.
use super::{Attempt, Lost, Route, fetch, refused_unbilled};
use crate::{
    judgment::same_model,
    stencil::{Notice, Rest, headers, meaning},
};
use psys_outlets::{
    BoxFuture, Cancel, Relevance, RelevanceRequest,
    budget::{Allowance, Task},
    capability::Lane,
    receipt::Outcome,
    relevance::scored,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// The service takes no larger body.
const MAX_BODY: usize = (1 << 20) - 1;
const MAX_REPLY: usize = 8 << 20;
/// How hard the service thinks about each item. `low` answers no sooner in
/// practice, and its best lines are often the wrong ones.
const THINKING: &str = "med";
/// Reading everything is better than waiting longer for advice.
const WAIT: Duration = Duration::from_secs(5);

/// Made by [`Cloud::spotlight`](crate::stencil::Cloud::spotlight). Clones share
/// the time that the service asked to be left alone.
#[derive(Clone)]
pub struct Spotlight {
    route: Route,
    rest: Rest,
}

impl Spotlight {
    /// The address of `route` is the full one.
    pub(crate) fn new(route: Route, rest: Rest) -> Self {
        Self {
            route: route.waiting(WAIT),
            rest,
        }
    }

    /// Admit every send to this budget. While it is closed nothing is scored.
    #[must_use]
    pub fn metered(mut self, budget: Arc<dyn Allowance>, task: Task) -> Self {
        self.route = self.route.metered(budget, task);
        self
    }

    /// Tell this session's host once if the service refuses.
    #[must_use]
    pub fn noticing(mut self, notice: Notice) -> Self {
        self.rest = self.rest.noticing(notice);
        self
    }

    async fn scores(&self, request: &RelevanceRequest, cancel: &Cancel) -> Option<Vec<f32>> {
        if request.items.is_empty() {
            return Some(Vec::new());
        }
        // The service puts each item right behind the probe.
        let probe = request.probe.trim_end();
        if probe.is_empty() || cancel.is_cancelled() || self.rest.resting() {
            return None;
        }
        let focus = &request.focus;
        let body = json!({
            "model":self.route.model,
            "state":{
                "task":focus.task,"commands":focus.commands,
                "said":focus.said,"intent":focus.intent,
            },
            "source":request.source,"items":request.items,
            "questions":{"line":{"probe":probe}},"thinking":THINKING,
        })
        .to_string();
        if body.len() > MAX_BODY {
            return None;
        }
        let send = self
            .route
            .bearer(self.route.client.post(self.route.root.clone()));
        let send = send
            .header("content-type", "application/json")
            .headers(headers("application/json"))
            .body(body);
        let mut attempt = self.route.begin(Lane::Rerank).ok()?;
        let reply = tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            reply = tokio::time::timeout(self.route.wait, fetch(send, MAX_REPLY)) => reply,
        };
        attempt.receipt.outcome = Outcome::Failed;
        let reply = match reply {
            Ok(Ok(reply)) => reply,
            lost => {
                if matches!(lost, Ok(Err(Lost::Unsent))) {
                    attempt.unsent();
                } else {
                    attempt.receipt.outcome = Outcome::Unknown;
                }
                self.rest.after(None, None);
                return None;
            }
        };
        attempt.receipt.provider_request_id = reply.id.clone();
        let body = reply.json();
        attempt.read(&body["usage"]["input_tokens"]);
        if !(200..300).contains(&reply.status) {
            if refused_unbilled(reply.status) {
                attempt.rejected();
            }
            let status = meaning(reply.status, &reply.bytes);
            self.rest.after(Some(status), reply.wait);
            return None;
        }
        let scores = self.read(&mut attempt, &body, request.items.len());
        if scores.is_some() {
            attempt.receipt.outcome = Outcome::Completed;
        } else {
            self.rest.after(Some(reply.status), None);
        }
        scores
    }

    fn read(&self, attempt: &mut Attempt, body: &Value, items: usize) -> Option<Vec<f32>> {
        let model = body["model"].as_str()?;
        if !same_model(&self.route.model, model) {
            return None;
        }
        attempt.receipt.resolved_model = Some(model.into());
        let scores = body["answers"]["line"]["scores"].as_array()?.iter();
        let scores: Option<Vec<_>> = scores.map(|s| s.as_f64().map(|s| s as f32)).collect();
        scored(scores?, items)
    }
}

impl Relevance for Spotlight {
    fn name(&self) -> &str {
        &self.route.model
    }

    fn score<'a>(
        &'a self,
        request: &'a RelevanceRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Option<Vec<f32>>> {
        Box::pin(self.scores(request, cancel))
    }
}
