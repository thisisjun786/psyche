// SPDX-License-Identifier: AGPL-3.0-only
//! One private measurement per dedicated judgment send. No prompts or answers.
use psys_outlets::judgment::{FallbackReason, JudgmentError, JudgmentUsage, Provenance};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgmentReceipt {
    pub question_ids: Vec<u64>,
    /// In the same order as question_ids. An interrupted send has no usable results.
    pub outcomes: Result<Vec<Result<(), FallbackReason>>, JudgmentError>,
    pub usage: Option<JudgmentUsage>,
    /// Who answered. None if nobody did.
    pub provenance: Option<Provenance>,
}
