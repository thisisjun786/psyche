// SPDX-License-Identifier: AGPL-3.0-only
//! Host-controlled boundaries for plugs and private runs.
pub mod dispatch;
pub mod graph;
pub mod history;
pub(crate) mod outbound;
pub mod preview;
pub mod private;
pub mod session;
use psyche_outlets::{
    commit::{RecordReader, Unsure},
    outlets::SourceRef,
};

use psyche_types::{ModelError, Request, Wire};

/// The masking of model requests, for embedding, reranking and image requests.
/// `hidden` holds the product's own protected values.
#[must_use]
pub fn screen(hidden: Vec<String>) -> std::sync::Arc<dyn psyche_outlets::Screen> {
    std::sync::Arc::new(Masking(hidden))
}

struct Masking(Vec<String>);

impl psyche_outlets::Screen for Masking {
    fn clean(&self, text: &str) -> Option<String> {
        outbound::Privacy(&self.0).text(text).ok()
    }

    fn holds(&self, text: &str) -> bool {
        let mut values = self.0.iter().filter(|value| !value.is_empty());
        values.any(|value| text.contains(value.as_str()))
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
