// SPDX-License-Identifier: AGPL-3.0-only
//! One model send. Only a matching terminal piece makes its blocks replayable.
use psys_outlets::model::{Diagnostic, Model};
use psys_outlets::script::ScriptStep;
use psys_outlets::store::Files;
use psys_outlets::usage;
use psys_types::{
    Answer, Block, Cancel, Format, ModelError, Piece, Receipt, Request, Reset, Stop, Usage,
};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;

/// A host replaced the arguments, or a withdrawal erased them.
pub(super) const WITHHELD: &str = "withheld arguments";

pub(super) struct Attempt {
    pub health: crate::RunHealth,
    pub model: Arc<dyn Model>,
    pub request: Request,
    /// The originals of its files.
    pub files: Option<Arc<dyn Files>>,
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
    /// Calls the driver must refuse, by their position among the calls, and
    /// why. The reason never quotes the arguments.
    pub refused: Vec<(usize, &'static str)>,
    pub receipt: Option<Receipt>,
    pub answer: Answer,
    pub text: String,
    /// Text already delivered, or None if no text delta arrived.
    pub shown: Option<String>,
    pub error: Option<ModelError>,
    /// The fixed text the model gave for this error, if it knows one.
    pub diagnostic: Option<Diagnostic>,
    /// The next step of a program that takes the place of the model.
    pub script: Option<ScriptStep>,
}

impl Report {
    /// The provider's own words about an error stay private.
    pub fn hide_reason(&mut self) {
        if let Some(ModelError::Fatal(reason)) = &mut self.error {
            *reason = super::Module::Gateway.cause().into_owned();
        }
    }

    fn new() -> Self {
        Self {
            refused: vec![],
            receipt: None,
            answer: Answer {
                blocks: vec![],
                end: None,
                native_stop: None,
            },
            text: String::new(),
            shown: None,
            error: None,
            diagnostic: None,
            script: None,
        }
    }

    pub(super) fn of_script(step: ScriptStep) -> Self {
        Self {
            script: Some(step),
            ..Self::new()
        }
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Attempt {
    pub async fn send(mut self, cancel: Cancel, mut preview: impl FnMut(String) + Send) -> Report {
        let mut report = Report::new();
        if cancel.is_cancelled() || self.stop.is_cancelled() {
            report.error = Some(ModelError::Cancelled);
            return report;
        }
        crate::host::outbound::drop_private_items(&mut self.request);
        let reads = self.model.reads(&self.request.model);
        if let Err(error) =
            super::media::fill(&mut self.request, reads, self.files.as_deref()).await
        {
            report.error = Some(error);
            return report;
        }
        let wire = match self
            .model
            .wire_after(&self.request, self.breakpoint.as_ref())
        {
            Ok(wire) => wire,
            Err(error) => {
                report.error = Some(error);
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
                    && match &result {
                        Ok(stop) => *stop == Stop::Refused,
                        Err(error) => usage::declined(error, &counts),
                    },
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
        report.text = visible(&mut report.answer.blocks, deltas);
        // The journal decides which calls it can hold as proposed.
        let Some((answer, blocked)) = psys_record::mask_answer(&report.answer) else {
            report.answer.blocks.clear();
            report.text.clear();
            // The provider sent an item that is not JSON. The stream is at
            // fault, not a local rule, so the driver can retry it.
            report.error = Some(match result {
                Err(error) => error,
                Ok(_) if cancel.is_cancelled() => ModelError::Cancelled,
                Ok(_) => ModelError::MalformedStream("Invalid model stream"),
            });
            return report;
        };
        report.refused = refusals(&report.answer.blocks, &blocked);
        report.answer = answer;
        let calls = report
            .answer
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Call { .. }));
        report.error = match result {
            Err(error) => Some(error),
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

/// Count calls, not blocks. `blocked` holds block positions.
pub(super) fn refusals(blocks: &[Block], blocked: &[usize]) -> Vec<(usize, &'static str)> {
    let calls = blocks.iter().enumerate().filter_map(|(at, block)| {
        let Block::Call { args, .. } = block else {
            return None;
        };
        Some((at, args))
    });
    calls
        .enumerate()
        .filter(|(_, (at, _))| blocked.contains(at))
        .map(|(offset, (_, args))| {
            let withheld = args.0 == psys_record::MASKED_ARGUMENTS;
            (
                offset,
                if withheld {
                    WITHHELD
                } else {
                    "invalid argument JSON"
                },
            )
        })
        .collect()
}

/// The finished text of each block a person may read. Reasoning has none.
pub(crate) fn said(blocks: &[Block]) -> Vec<String> {
    let mut texts = Vec::new();
    for block in blocks {
        match block {
            Block::Text(value) => texts.push(value.clone()),
            Block::Opaque { provider, raw, .. } if provider == Format::Responses.name() => {
                if let Ok(item) = serde_json::from_str::<serde_json::Value>(&raw.0)
                    && item["type"] == "message"
                    && item["role"] == "assistant"
                {
                    let parts = item["content"].as_array().into_iter().flatten();
                    let parts: Vec<_> = parts
                        .filter(|part| part["type"] == "output_text")
                        .filter_map(|part| part["text"].as_str())
                        .collect();
                    if !parts.is_empty() {
                        texts.push(parts.concat());
                    }
                }
            }
            _ => {}
        }
    }
    texts
}

// Responses may carry the finished text inside a signed item. Preserve that
// item verbatim and avoid sending a second copy of the preview on replay.
pub(crate) fn visible(blocks: &mut Vec<Block>, deltas: String) -> String {
    let finished = said(blocks);
    if !finished.is_empty() {
        return finished.concat();
    }
    if !deltas.is_empty() {
        blocks.push(Block::Text(deltas.clone()));
    }
    deltas
}
