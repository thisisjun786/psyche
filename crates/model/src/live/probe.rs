// SPDX-License-Identifier: AGPL-3.0-only
//! Hold a [`Gateway`] to what its models have shown, and let a registry try
//! them over the same route that later requests use.
use super::{
    Gateway, Thought,
    subscription::Provider,
    transport::{Carrier, Http},
};
use crate::capability::demands;
use psyche_outlets::{
    BoxFuture, Cancel,
    capability::{
        Answered, Capability, InvalidRoute, Lane, Output, Reason, Record, Refusal, RouteKey,
        RouteKind, Subject, Trial, Trouble,
    },
    model::{Block, Diagnostic, Format, Model, ModelError, Piece, Request, Stop, Wire},
    thinking::{ALWAYS_THINKS, NO_BUDGET, Protocol},
    usage::merge,
    wire::visible_text,
};
use psyche_types::Usage;
use std::sync::{Arc, Mutex, PoisonError};

/// Shown for every [`Refusal`]. The option follows in the error itself.
const UNPROVEN: &str = "The model was not asked, because no probe has verified an option of this request. Choose another setting or probe the model again.";

pub(super) fn diagnostic(reason: &str) -> Option<Diagnostic> {
    let text = [UNPROVEN, ALWAYS_THINKS, NO_BUDGET]
        .into_iter()
        .find(|text| reason.starts_with(text))?;
    Some(Diagnostic {
        text,
        resumes: None,
    })
}

impl Http {
    fn key(&self) -> &str {
        let key = self.key.to_str().unwrap_or_default();
        key.strip_prefix("Bearer ").unwrap_or(key)
    }
}

impl Gateway {
    /// Allow only what these records verify, for exactly these models on this
    /// route. Any other request fails before it opens a connection or starts a
    /// client. The first record of a model on this route counts, also if it is
    /// stale. Register again after the route changes and bind the new record.
    #[must_use]
    pub fn verified(&self, records: Vec<Arc<Record>>) -> Self {
        let mut route = self.clone();
        route.verified = Some(Arc::new(records));
        route
    }

    /// Whether the bound records verify everything this request asks for.
    /// Without records every request passes.
    ///
    /// # Errors
    /// Names the first option that is not verified.
    pub fn permits(&self, wire: &Wire) -> Result<(), Refusal> {
        let Some(records) = &self.verified else {
            return Ok(());
        };
        // Check the form that this route really reads.
        let bytes = match &self.carrier {
            Carrier::Subscription(_) => &wire.plain,
            Carrier::Http(_) | Carrier::Direct(_) | Carrier::Grok(..) => &wire.bytes,
        };
        let (model, options) = demands(self.format, bytes);
        let here = self.place().ok();
        let record = records.iter().find(|record| {
            let route = &record.current.route;
            // An update of the client only warns, so its version is left out.
            let recorded = (route.route_kind, route.api_protocol.as_str());
            route.lane == Lane::Text
                && route.model_id == model
                && here.as_ref().is_some_and(|(kind, protocol, place)| {
                    recorded == (*kind, *protocol) && route.provider_or_endpoint == *place
                })
        });
        match record {
            Some(record) => record.allow(&options),
            None => Err(Refusal {
                lane: Lane::Text,
                option: options.into_iter().next().unwrap_or(Capability::Answer),
                reason: Reason::Unregistered,
            }),
        }
    }

    pub(super) fn admits(&self, wire: &Wire) -> Result<(), ModelError> {
        self.permits(wire)
            .map_err(|refusal| ModelError::Fatal(format!("{UNPROVEN} {refusal}")))
    }

    /// The kind, protocol and public place of this route.
    fn place(&self) -> Result<(RouteKind, &'static str, String), InvalidRoute> {
        Ok(match &self.carrier {
            Carrier::Http(http) => {
                let protocol = match self.format {
                    Format::Messages => Protocol::Messages,
                    Format::Responses if http.riya.is_some() => Protocol::Chat,
                    Format::Responses => Protocol::Responses,
                };
                let place = RouteKey::endpoint(&http.url)?;
                (RouteKind::Api, protocol.name(), place)
            }
            Carrier::Subscription(lane) => {
                let protocol = match lane.provider {
                    Provider::Claude => "claude-stream-json",
                    Provider::Codex => "codex-app-server",
                    provider => provider.name(),
                };
                (RouteKind::Cli, protocol, lane.provider.name().to_owned())
            }
            Carrier::Direct(_) => {
                let place = Provider::ChatGpt.name().to_owned();
                (RouteKind::SignIn, Protocol::Responses.name(), place)
            }
            Carrier::Grok(http, _) => {
                let place = RouteKey::endpoint(&http.url)?;
                (RouteKind::SignIn, Protocol::Chat.name(), place)
            }
        })
    }

    /// Describe this connection for a registration. An official client is
    /// asked for its version. Nothing is sent to a provider.
    ///
    /// # Errors
    /// Fails if the model name cannot be stored.
    pub async fn route_key(&self, model: &str) -> Result<RouteKey, InvalidRoute> {
        let (route_kind, protocol, place) = self.place()?;
        let client_version = match &self.carrier {
            Carrier::Subscription(lane) => lane.version().await,
            _ => None,
        };
        let route = RouteKey {
            lane: Lane::Text,
            route_kind,
            api_protocol: protocol.to_owned(),
            provider_or_endpoint: place,
            client_version,
            model_id: model.to_owned(),
        };
        route.check()?;
        if self.reveals(model) {
            return Err(InvalidRoute);
        }
        Ok(route)
    }

    async fn answer(&self, request: &Request, cancel: &Cancel) -> Result<Answered, Trouble> {
        let witness = Arc::new(Mutex::new(Thought::default()));
        let mut route = self.clone();
        // A trial asks for what is not verified yet. Its budget and
        // measurements stay in force.
        route.verified = None;
        route.trial = true;
        route.previous = None;
        route.recorder.witness = Some(witness.clone());
        // The route cannot express this option, so no request can use it.
        let wire = route.wire(request).map_err(|_| Trouble::Refused)?;
        let mut stream = route.send(&wire, cancel).await.map_err(trouble)?;
        let (mut answer, mut blocks, mut usage) =
            (Answered::default(), String::new(), Usage::default());
        loop {
            let piece = stream.next().await.ok_or(Trouble::Inconclusive)?;
            match piece.map_err(trouble)? {
                Piece::Text(part) => answer.text.push_str(&part),
                Piece::Usage(update) => merge(&mut usage, update),
                Piece::Block(Block::Call { tool, args, .. }) => answer.calls.push((tool, args)),
                Piece::Block(Block::Text(part)) => blocks.push_str(&part),
                Piece::Block(Block::Opaque { raw, .. }) => {
                    let parts = visible_text(&raw);
                    // Whatever is not readable text is thinking.
                    answer.thinking |= parts.is_empty();
                    for part in parts {
                        if let Block::Text(part) = part {
                            blocks.push_str(&part);
                        }
                    }
                }
                Piece::Block(Block::Image { .. } | Block::Result { .. }) => {}
                Piece::End(Stop::Done | Stop::Calls) => break,
                Piece::End(Stop::Refused | Stop::CutOff) => return Err(Trouble::Inconclusive),
            }
        }
        drop(stream);
        if answer.text.is_empty() {
            answer.text = blocks;
        }
        let thought = *witness.lock().unwrap_or_else(PoisonError::into_inner);
        answer.thinking |= thought.seen;
        answer.thinking_tokens = thought.tokens;
        answer.output_tokens = usage.output;
        Ok(answer)
    }
}

/// `Fatal` can mean a bad key or an unknown account, so it proves nothing
/// about the option.
fn trouble(error: ModelError) -> Trouble {
    match error {
        ModelError::Refused(_) => Trouble::Refused,
        ModelError::Cancelled => Trouble::Cancelled,
        _ => Trouble::Inconclusive,
    }
}

impl Subject for Gateway {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            let Trial::Text(request) = trial else {
                return Err(Trouble::Refused);
            };
            self.answer(request, cancel).await.map(Output::Text)
        })
    }

    fn reveals(&self, text: &str) -> bool {
        // A sign-in's token changes and is never in reach of a registration.
        let Carrier::Http(http) = &self.carrier else {
            return false;
        };
        let key = http.key();
        !key.is_empty() && text.contains(key)
    }
}
