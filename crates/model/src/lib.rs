// SPDX-License-Identifier: AGPL-3.0-only
//! Only a complete model response can supply executable calls.
#![forbid(unsafe_code)]
pub mod adapter;
pub mod capability;
pub mod coralbricks;
pub mod judgment;
pub mod lanes;
mod live;
pub mod meter;
pub mod relay;
pub mod stencil;
pub mod voice;
/// Sign in to a ChatGPT subscription.
pub mod chatgpt {
    pub use crate::live::{
        AuthError, BrowserLogin, DeviceLogin, Login, codex_models, codex_signed_in,
    };
}
/// Provider keys kept by the operating system.
pub mod keychain {
    pub use crate::live::keychain::{Entry, KeychainError, listed};
}
pub use live::{
    ClientLogin, ClientStep, Clock, Connection, Cutoff, DevicePrompt, Gateway, GrokSession,
    Listing, OAuthClient, Offered, Provider, RiyaReceipt, SETTLES_WITHIN, SignIn, Standing,
    Subscription, recorded_diagnostic, responses_diagnostic, settle, subscription_diagnostic,
};
use psys_outlets::model::{Answering, ModelError, Piece, Stop};
use psys_types::Cancel;

/// Journal every piece, including a partial answer, but only release complete
/// calls after the provider's terminal event. The caller also records failure.
pub async fn collect(
    stream: &mut dyn Answering,
    cancel: &Cancel,
    mut record: impl FnMut(&Piece) -> Result<(), ModelError>,
) -> Result<Vec<Piece>, ModelError> {
    let mut pieces = vec![];
    loop {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let piece = stream
            .next()
            .await
            .ok_or(ModelError::Later { after_ms: None })??;
        record(&piece)?;
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        match piece {
            Piece::End(Stop::CutOff) => return Err(ModelError::Later { after_ms: None }),
            Piece::End(Stop::Refused) => {
                return Err(ModelError::Refused("model refused request".into()));
            }
            Piece::End(Stop::Done | Stop::Calls) => {
                pieces.push(piece);
                return Ok(pieces);
            }
            Piece::Text(_) | Piece::Block(_) | Piece::Usage(_) => pieces.push(piece),
        }
    }
}
