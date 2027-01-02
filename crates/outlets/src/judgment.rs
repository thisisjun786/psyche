// SPDX-License-Identifier: AGPL-3.0-only
//! A probability adapter, separate from the writing model and action plugs.
//! A text model is not a judgment provider by itself. An adapter has to ask it
//! for a fixed JSON schema and turn only valid answers into judgments.
//!
//! ```compile_fail
//! use psys_outlets::{judgment::JudgmentProvider, model::Model};
//! fn text_judge(model: &dyn Model) -> &dyn JudgmentProvider { model }
//! ```
use crate::{BoxFuture, Cancel};
pub use psys_types::judgment::*;
use std::num::NonZeroUsize;

/// Product-bound path and limits. Dropping the future must stop the send.
/// Count dropped sends when classifying persistent gateway failure.
/// Never parse generated prose as a probability distribution. Values that a
/// model filled into a requested schema are acceptable after validation.
pub trait JudgmentProvider: Send + Sync {
    fn model_path(&self) -> &str;
    /// The model that is asked first, for a person to read.
    fn model(&self) -> &str {
        self.model_path()
    }
    /// The host's name for the connection behind `model_path`.
    fn route(&self) -> &str {
        self.model_path()
    }
    fn batch_cap(&self) -> NonZeroUsize;
    fn supports_box(&self) -> bool {
        false
    }
    /// The longest one send may take. The scope's deadline still applies.
    fn time_limit_ms(&self) -> u64 {
        500
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse>;
    /// What the runner calls, right after checking the sources. A provider that
    /// sends the questions more than once must ask `standing` before each
    /// further send and give up if it is false.
    fn send_while<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        self.send(questions, cancel)
    }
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
