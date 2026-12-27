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

/// Whether every original behind a request may still be used. False on
/// withdrawal or uncertainty.
pub type SourceCheck<'a> = dyn Fn() -> BoxFuture<'a, bool> + Send + Sync + 'a;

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

    /// Like `judge`, with originals that can be withdrawn at any time. An
    /// outlet that splits a request must also check between its sends.
    fn judge_while<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            if !standing().await {
                return Err(JudgmentError::StaleRevision);
            }
            let outcomes = self.judge(request, cancel).await?;
            if !standing().await {
                return Err(JudgmentError::StaleRevision);
            }
            Ok(outcomes)
        })
    }
}
