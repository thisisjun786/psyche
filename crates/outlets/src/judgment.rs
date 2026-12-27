// SPDX-License-Identifier: MIT
//! A dedicated probability adapter, separate from the writing model and action plugs.
//! A text model cannot be substituted for a judgment provider.
//!
//! ```compile_fail
//! use psyche_outlets::{judgment::JudgmentProvider, model::Model};
//! fn text_judge(model: &dyn Model) -> &dyn JudgmentProvider { model }
//! ```
use crate::{BoxFuture, Cancel};
pub use psyche_types::judgment::*;
use std::num::NonZeroUsize;

/// Product-bound path and limits. Dropping the future must stop the send.
/// Count dropped sends when classifying persistent gateway failure.
/// Never parse generated prose as a probability distribution.
pub trait JudgmentProvider: Send + Sync {
    fn model_path(&self) -> &str;
    fn batch_cap(&self) -> NonZeroUsize;
    fn supports_box(&self) -> bool {
        false
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse>;
}

/// Returns one advisory outcome per input, in input order. A batch error
/// invalidates the entire result, including any earlier chunks.
pub trait JudgmentOutlet: Send + Sync {
    /// The host can use this to fit interactive work into one send.
    fn batch_cap(&self) -> Option<NonZeroUsize> {
        None
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>>;
}
