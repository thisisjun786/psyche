// SPDX-License-Identifier: MIT
//! One model send. Only a matching terminal piece makes its blocks replayable.
use crate::host::outbound::Privacy;
use psyche_model::usage;
use psyche_outlets::model::Model;
use psyche_types::{
    Answer, Block, Cancel, Format, ModelError, Piece, Receipt, Request, Reset, Stop, Usage,
};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;

pub(super) struct Attempt {
    pub health: crate::RunHealth,
    pub model: Arc<dyn Model>,
    pub request: Request,
    pub hidden: Vec<String>,
    pub format: Format,
    pub reset: Option<Reset>,
    pub number: u64,
    pub attempt: u64,
    pub previous: Option<Receipt>,
    pub breakpoint: Option<Receipt>,
    pub timeout: Duration,
    pub stop: Cancel,
}

pub(super) struct Report {
    pub receipt: Option<Receipt>,
    pub answer: Answer,
    pub text: String,
    /// Masked text already delivered, or None if no text delta arrived.
    pub shown: Option<String>,
    pub error: Option<ModelError>,
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Attempt {
    pub async fn send(mut self, cancel: Cancel, mut preview: impl FnMut(String) + Send) -> Report {
        let mut report = Report {
            receipt: None,
            answer: Answer {
                blocks: vec![],
                end: None,
                native_stop: None,
            },
            text: String::new(),
            shown: None,
            error: None,
        };
        if cancel.is_cancelled() || self.stop.is_cancelled() {
            report.error = Some(ModelError::Cancelled);
            return report;
        }
        let privacy = Privacy(&self.hidden);
        // The checker and adapter share one error channel. Only the adapter
        // can report a provider failure, even when both return Fatal.
        let mut adapter_error = false;
        let wire = match privacy.wire(&mut self.request, |request| {
            let encoded = self.model.wire_after(request, self.breakpoint.as_ref());
            adapter_error = encoded.is_err();
            encoded
        }) {
            Ok(wire) => wire,
            Err(error) => {
                report.error = Some(if adapter_error {
                    error
                } else {
                    ModelError::LocalPolicyBlock
                });
                return report;
            }
        };
        if cancel.is_cancelled() || self.stop.is_cancelled() {
            report.error = Some(ModelError::Cancelled);
            return report;
        }

        // Keep observations outside the future so a timeout retains them too.
        let mut counts = Usage::default();
        let mut first_piece_ms = None;
        let mut deltas = String::new();
        let sent_ms = now_ms();
        // Encoding can take time. A stop during it must prevent submission.
        let Some(send) = self
            .health
            .release(|| Some(self.model.send(&wire, &cancel)))
        else {
            report.error = Some(ModelError::Cancelled);
            return report;
        };
        let receive = async {
            let mut stream = send.await?;
            loop {
                tokio::task::consume_budget().await;
                if cancel.is_cancelled() || self.stop.is_cancelled() {
                    return Err(ModelError::Cancelled);
                }
                let piece = stream
                    .next()
                    .await
                    .ok_or(ModelError::Later { after_ms: None })??;
                if matches!(piece, Piece::Text(_) | Piece::Block(_)) {
                    first_piece_ms.get_or_insert_with(now_ms);
                }
                match piece {
                    Piece::Usage(update) => usage::merge(&mut counts, update),
                    Piece::Text(delta) => {
                        deltas.push_str(&delta);
                        preview(delta);
                    }
                    Piece::Block(block) => report.answer.blocks.push(block),
                    Piece::End(stop) => return Ok(stop),
                }
            }
        };
        let result = tokio::select! {
            biased;
            _ = self.health.stopped() => {
                cancel.cancel();
                Err(ModelError::Cancelled)
            }
            _ = self.stop.cancelled() => {
                cancel.cancel();
                Err(ModelError::Cancelled)
            }
            _ = cancel.cancelled() => Err(ModelError::Cancelled),
            // Mark the deadline before select drops the losing gateway send.
            // Its drop guard settles the retry budget before handlers run.
            _ = async {
                sleep(self.timeout).await;
                cancel.expire();
            } => Err(ModelError::Later { after_ms: None }),
            result = receive => result,
        };
        if matches!(result, Err(ModelError::BudgetDeferred(_))) {
            report.error = result.err();
            return report;
        }
        report.receipt = Some(usage::receipt_after(
            usage::Attempt {
                rejected: first_piece_ms.is_none()
                    && !cancel.is_cancelled()
                    && matches!(
                        result,
                        Err(ModelError::TooLong | ModelError::Refused(_)) | Ok(Stop::Refused)
                    ),
                request: self.number,
                attempt: self.attempt,
                model: &self.request.model,
                format: self.format,
                sent_ms,
                first_piece_ms,
                ended_ms: now_ms(),
                reset: self.reset,
            },
            &wire,
            counts,
            self.previous.as_ref(),
        ));
        // Mask editable fields before checking immutable metadata. The journal
        // then checks the exact representation used for dispatch and revival.
        let blocks = &mut report.answer.blocks;
        if psyche_record::mask_received_fields(blocks, &self.hidden).is_none()
            || privacy.received(blocks).is_err()
        {
            blocks.clear();
            report.error = Some(ModelError::LocalPolicyBlock);
            return report;
        }
        report.text = visible(blocks, deltas);
        let Some((answer, _)) = psyche_record::mask_answer(&report.answer, &self.hidden) else {
            report.answer.blocks.clear();
            report.text.clear();
            report.error = Some(ModelError::LocalPolicyBlock);
            return report;
        };
        report.answer = answer;
        let calls = report
            .answer
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Call { .. }));
        report.error = match result {
            Err(error) => Some(privacy.error(error)),
            Ok(_) if cancel.is_cancelled() => Some(ModelError::Cancelled),
            Ok(Stop::CutOff) => {
                report.answer.end = Some(Stop::CutOff);
                Some(ModelError::Later { after_ms: None })
            }
            Ok(Stop::Refused) => {
                report.answer.end = Some(Stop::Refused);
                Some(ModelError::Refused("provider refused answer".into()))
            }
            Ok(Stop::Calls) if !calls => Some(ModelError::MalformedStream("Missing tool calls.")),
            Ok(Stop::Done) if calls => Some(ModelError::MalformedStream("Unexpected tool calls.")),
            Ok(stop) => {
                report.answer.end = Some(stop);
                None
            }
        };
        report
    }
}

// Responses may carry the finished text inside a signed item. Preserve that
// item verbatim and avoid sending a second copy of the preview on replay.
pub(crate) fn visible(blocks: &mut Vec<Block>, deltas: String) -> String {
    let mut text = String::new();
    let mut finished = false;
    for block in blocks.iter() {
        match block {
            Block::Text(value) => {
                finished = true;
                text.push_str(value);
            }
            Block::Opaque { provider, raw, .. } if provider == Format::Responses.name() => {
                if let Ok(item) = serde_json::from_str::<serde_json::Value>(&raw.0)
                    && item["type"] == "message"
                    && item["role"] == "assistant"
                {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text"
                            && let Some(value) = part["text"].as_str()
                        {
                            finished = true;
                            text.push_str(value);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if finished {
        return text;
    }
    if !deltas.is_empty() {
        blocks.push(Block::Text(deltas.clone()));
    }
    deltas
}
