// SPDX-License-Identifier: AGPL-3.0-only
//! Background work on CoralBricks with the usual background model behind it. The
//! usual one takes over only while the service says that it cannot answer, and
//! the owner is told. A conversation never gets a second model this way.
use crate::cloud::Service;
use psys_outlets::{
    BoxFuture, Cancel,
    media::Reads,
    model::{Answering, Block, Diagnostic, Model, ModelError, Piece, Request, Wire},
    usage::{MeasuredModel, Measurement},
};
use psys_types::{CallProfile, Receipt};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

pub(super) struct Backed<M: ?Sized> {
    pub first: Arc<M>,
    pub spare: Arc<M>,
    /// Says whether `first` is away.
    pub service: Service,
    /// The model that `first` serves here.
    pub model: String,
    /// What the spare runs on.
    pub profile: CallProfile,
    /// Whether the owner heard about the current outage.
    pub told: Arc<AtomicBool>,
}

impl<M: Model + ?Sized> Backed<M> {
    fn for_first(&self, wire: &Wire) -> bool {
        #[derive(serde::Deserialize)]
        struct Header {
            model: String,
        }
        serde_json::from_slice::<Header>(&wire.bytes).is_ok_and(|header| header.model == self.model)
    }

    fn adapted(&self, request: &Request) -> Request {
        let mut request = request.clone();
        request.model.clone_from(&self.profile.model);
        request.effort.clone_from(&self.profile.effort);
        request.thinking.clone_from(&self.profile.thinking);
        // Only the model that wrote it can read it.
        for block in request.messages.iter_mut().flat_map(|m| &mut m.blocks) {
            match block {
                Block::Opaque { model, .. } => model.clear(),
                Block::Call { item_id, .. } => *item_id = None,
                _ => {}
            }
        }
        request
    }

    fn away(&self) -> bool {
        let away = self.service.resting();
        if !away {
            self.told.store(false, Relaxed);
        } else if !self.told.swap(true, Relaxed) {
            crate::report()(&format!(
                "CoralBricks does not answer now. Background work uses {} until it does",
                self.profile.model
            ));
        }
        away
    }
}

impl<M: Model + ?Sized> Model for Backed<M> {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        if self.away() {
            self.spare.wire(&self.adapted(request))
        } else {
            self.first.wire(request)
        }
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        if self.away() {
            self.spare.wire(&self.adapted(request))
        } else {
            self.first.wire_after(request, prior)
        }
    }

    fn reads(&self, model: &str) -> Reads {
        self.first.reads(model)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.first
            .diagnostic(error)
            .or_else(|| self.spare.diagnostic(error))
    }

    fn moved(&self, wire: &Wire) -> bool {
        self.for_first(wire) && self.service.resting()
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        if !self.for_first(wire) {
            return self.spare.send(wire, cancel);
        }
        Box::pin(async move {
            let answer = self.first.send(wire, cancel).await;
            let answer = answer.map_err(|error| retried(&self.service, error))?;
            Ok(Box::new(Watched {
                answer,
                service: &self.service,
            }) as Box<dyn Answering>)
        })
    }
}

impl MeasuredModel for Backed<dyn MeasuredModel> {
    fn observed(&self, emit: Arc<dyn Fn(Measurement) + Send + Sync>) -> Arc<dyn Model> {
        Arc::new(Backed::<dyn Model> {
            first: self.first.observed(emit.clone()),
            spare: self.spare.observed(emit),
            service: self.service.clone(),
            model: self.model.clone(),
            profile: self.profile.clone(),
            told: self.told.clone(),
        })
    }
}

/// A failure that sent the service to rest is worth one more try, because that
/// one goes to the spare.
fn retried(service: &Service, error: ModelError) -> ModelError {
    match error {
        ModelError::Fatal(_) | ModelError::Later { .. } if service.resting() => {
            ModelError::Later { after_ms: None }
        }
        error => error,
    }
}

struct Watched<'a> {
    answer: Box<dyn Answering + 'a>,
    service: &'a Service,
}

impl Answering for Watched<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            let piece = self.answer.next().await?;
            Some(piece.map_err(|error| retried(self.service, error)))
        })
    }
}
