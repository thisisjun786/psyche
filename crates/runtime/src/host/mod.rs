// SPDX-License-Identifier: MIT
//! Host-controlled boundaries for plugs and private runs.
pub mod dispatch;
pub mod graph;
pub mod history;
pub(crate) mod outbound;
pub mod preview;
pub mod private;
pub mod session;
use psyche_outlets::{
    commit::{Commit, Unsure},
    outlets::SourceRef,
};

/// Check immediately before building a request. Uncertainty after the retry
/// must stop preparation, even if the previous request succeeded.
pub async fn fallen(seat: &dyn Commit, sources: &[SourceRef]) -> Result<Vec<SourceRef>, Unsure> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    match seat.fallen(sources).await {
        Ok(gone) => Ok(gone),
        Err(_) => seat.fallen(sources).await,
    }
}
