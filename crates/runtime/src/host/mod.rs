// SPDX-License-Identifier: AGPL-3.0-only
//! Host-controlled boundaries for plugs and private runs.
pub mod dispatch;
pub mod graph;
pub mod history;
pub(crate) mod outbound;
pub mod preview;
pub mod private;
pub mod session;
use psys_outlets::{
    commit::{RecordReader, Unsure},
    outlets::SourceRef,
};

use psys_types::{ModelError, Request, Wire};

/// The screen for embedding, reranking and image requests. Automatic masking is
/// off, so every text passes unchanged and `_hidden` has no effect.
#[must_use]
pub fn screen(_hidden: Vec<String>) -> std::sync::Arc<dyn psys_outlets::Screen> {
    std::sync::Arc::new(PassThrough)
}

struct PassThrough;

impl psys_outlets::Screen for PassThrough {
    fn clean(&self, text: &str) -> Option<String> {
        Some(text.into())
    }

    fn holds(&self, _: &str) -> bool {
        false
    }
}

impl outbound::Privacy<'_> {
    /// A failure before encoding belongs to the local checker. Preserve the
    /// adapter's own classification once it has received a safe request.
    pub(crate) fn checked_wire(
        &self,
        request: &mut Request,
        encode: impl FnOnce(&Request) -> Result<Wire, ModelError>,
    ) -> Result<Wire, ModelError> {
        let mut checked = false;
        self.wire(request, |safe| {
            checked = true;
            encode(safe)
        })
        .map_err(|error| {
            if checked {
                error
            } else {
                ModelError::LocalPolicyBlock
            }
        })
    }
}

/// Check immediately before building a request. Uncertainty after the retry
/// must stop preparation, even if the previous request succeeded.
pub async fn fallen(
    seat: &dyn RecordReader,
    sources: &[SourceRef],
) -> Result<Vec<SourceRef>, Unsure> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    match seat.fallen(sources).await {
        Ok(gone) => Ok(gone),
        Err(_) => seat.fallen(sources).await,
    }
}
