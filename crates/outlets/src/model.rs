// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The model. Making the bytes and sending them are apart, so that the bytes can be tested without a model.
use crate::{BoxFuture, Cancel};
pub use psyche_types::{
    Affinity, Answer, Block, ConversationItem as Message, Format, Instructions, ModelError, Piece,
    Receipt, Request, Reset, Role, Shortened, Stop, Tool, Usage, Wire,
};
pub trait Answering: Send {
    /// `None` before a `Piece::End` means the answer broke off: it is `Later`, and none of its calls run.
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>>;
}
pub trait Model: Send + Sync {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError>;
    /// The prior distinct request supplies the cache breakpoint for this send.
    /// Adapters without movable marks can use the ordinary encoder.
    fn wire_after(&self, request: &Request, _prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        self.wire(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>>;
}
