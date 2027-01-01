// SPDX-License-Identifier: AGPL-3.0-only
//! The model. Making the bytes and sending them are apart, so that the bytes can be tested without a model.
use crate::{At, BoxFuture, Cancel, media::Reads};
pub use psys_types::{
    Affinity, Answer, Block, ConversationItem as Message, Format, HttpFailure, Instructions,
    ModelError, Piece, Receipt, Request, Reset, Role, Shortened, Stop, Tool, Usage, Wire,
};
pub trait Answering: Send {
    /// `None` before a `Piece::End` means the answer broke off: it is `Later`, and none of its calls run.
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>>;
}
/// A fixed text about a failure, safe to journal and to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub text: &'static str,
    /// When a reached limit resets.
    pub resumes: Option<At>,
}
pub trait Model: Send + Sync {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError>;
    /// The prior distinct request supplies the cache breakpoint for this send.
    /// Adapters without movable marks can use the ordinary encoder.
    fn wire_after(&self, request: &Request, _prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        self.wire(request)
    }
    /// What files this model takes here besides text. A file it does not take
    /// is refused before it is recorded. A wrapper passes this call through.
    fn reads(&self, _model: &str) -> Reads {
        Reads::NOTHING
    }
    /// Explain an error of this model from its own list of fixed texts. Other
    /// errors can carry provider text and must stay unexplained. A wrapper
    /// passes this call through.
    fn diagnostic(&self, _error: &ModelError) -> Option<Diagnostic> {
        None
    }
    /// Whether these bytes are for a connection that no longer serves, so that
    /// a retry has to encode the request again. Otherwise a retry resends them.
    fn moved(&self, _wire: &Wire) -> bool {
        false
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>>;
}
/// One connection shared by several users. Every hook reaches the model itself.
impl<M: Model + ?Sized> Model for std::sync::Arc<M> {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        (**self).wire(request)
    }
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        (**self).wire_after(request, prior)
    }
    fn reads(&self, model: &str) -> Reads {
        (**self).reads(model)
    }
    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        (**self).diagnostic(error)
    }
    fn moved(&self, wire: &Wire) -> bool {
        (**self).moved(wire)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        (**self).send(wire, cancel)
    }
}
