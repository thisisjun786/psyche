// SPDX-License-Identifier: AGPL-3.0-only
//! One batch of independent questions to the core's judge.
use psys_outlets::{Cancel, judgment::*};
use std::{future::poll_fn, pin::pin, task::Poll};

/// Compare at most this many entries in one batch.
pub const CANDIDATE_LIMIT: usize = 16;

/// Independent questions over one snapshot, asked in a single request.
pub(crate) struct Stage<'j> {
    pub outlet: &'j dyn JudgmentOutlet,
    pub scope: JudgmentScope,
    pub min_confidence: f32,
    pub cancel: &'j Cancel,
}

impl Stage<'_> {
    /// Answers in question order. None is missing, late, malformed or below
    /// the confidence floor. Answers that cannot be matched are all None. The
    /// second value says why a question went unanswered. Doubt is an answer.
    pub async fn ask(&self, checks: Vec<(String, Primitive)>) -> Result<Asked, JudgmentError> {
        if self.cancel.is_cancelled() {
            return Err(JudgmentError::Cancelled);
        }
        let primitives: Vec<_> = checks.iter().map(|(_, p)| p.clone()).collect();
        let request = JudgmentBatchRequest {
            questions: checks
                .into_iter()
                .enumerate()
                .map(|(index, (prompt, primitive))| JudgmentQuestion {
                    id: index as u64,
                    scope: self.scope.clone(),
                    prompt,
                    inputs: vec![],
                    primitive,
                    min_confidence: self.min_confidence,
                    depends_on: None,
                })
                .collect(),
        };
        request.validate()?;
        // The host's stop or deadline ends the wait even if the outlet hangs.
        let mut reply = pin!(self.outlet.judge(request, self.cancel));
        let mut stopped = pin!(self.cancel.cancelled());
        let answers = poll_fn(|cx| match reply.as_mut().poll(cx) {
            Poll::Pending => stopped
                .as_mut()
                .poll(cx)
                .map(|()| Err(JudgmentError::Cancelled)),
            ready => ready,
        })
        .await?;
        if self.cancel.is_cancelled() {
            return Err(JudgmentError::Cancelled);
        }
        if answers.len() != primitives.len() {
            let none = vec![None; primitives.len()];
            return Ok((none, Some(FallbackReason::InvalidResponse)));
        }
        let missing = answers.iter().find_map(|answer| match answer {
            Ok(_) | Err(FallbackReason::LowConfidence) => None,
            Err(reason) => Some(*reason),
        });
        let answers = answers
            .into_iter()
            .zip(&primitives)
            .map(|(answer, primitive)| {
                answer.ok().filter(|a| {
                    a.confidence(primitive)
                        .is_some_and(|c| c >= self.min_confidence)
                })
            })
            .collect();
        Ok((answers, missing))
    }
}

/// Usable answers, and why one is missing.
pub(crate) type Asked = (Vec<Option<Judgment>>, Option<FallbackReason>);

pub(crate) fn noul(answer: &Option<Judgment>) -> Option<f32> {
    match answer {
        Some(Judgment::Noul { yes }) => Some(*yes),
        _ => None,
    }
}

pub(crate) fn agreed(answer: &Option<Judgment>) -> bool {
    noul(answer).is_some_and(|yes| yes > 0.5)
}
