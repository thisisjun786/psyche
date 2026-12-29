// SPDX-License-Identifier: AGPL-3.0-only
//! One private measurement per dedicated judgment send. No prompts or answers.
use psyche_outlets::judgment::{FallbackReason, JudgmentError, JudgmentUsage};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgmentReceipt {
    pub question_ids: Vec<u64>,
    /// In the same order as question_ids. An interrupted send has no usable results.
    pub outcomes: Result<Vec<Result<(), FallbackReason>>, JudgmentError>,
    pub usage: Option<JudgmentUsage>,
}
