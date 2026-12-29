// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::model::*;
use std::sync::atomic::Ordering;

use super::Control;
use crate::host::outbound::Privacy;

pub(super) enum Reply {
    Unreadable,
    Calls(Vec<Block>),
    Done(String, Vec<Block>),
}

pub(super) async fn answer(
    model: &dyn Model,
    request: &mut Request,
    wire: &mut Option<Wire>,
    control: &Control<'_>,
    usage: &mut Vec<Usage>,
    log: Option<&super::ClaimLog>,
) -> Result<Reply, ModelError> {
    if control.stopped().is_some() {
        return Err(ModelError::Cancelled);
    }
    // A transport retry resends exactly the same bytes.
    let new_request = wire.is_none();
    let wire = match wire {
        Some(wire) => wire,
        None => {
            wire.insert(Privacy(control.hidden).checked_wire(request, |safe| model.wire(safe))?)
        }
    };
    if control.stopped().is_some() {
        return Err(ModelError::Cancelled);
    }
    let mut attempt = Attempt {
        usage,
        counts: Usage::default(),
        measurement: log.map(|log| log.begin(wire, new_request)),
        direct: control.direct,
        started: false,
        declined: false,
    };
    let received = receive(model, wire, control, &mut attempt);
    let result = match control.attempt {
        Some(limit) => match tokio::time::timeout(limit, received).await {
            Ok(result) => result,
            // Dropping the stream stopped this send. The caller sends again while
            // the total has room.
            Err(_) => {
                control
                    .cut
                    .store(control.received.load(Ordering::Relaxed), Ordering::Relaxed);
                Err(ModelError::Later { after_ms: None })
            }
        },
        None => received.await,
    };
    if matches!(result, Err(ModelError::BudgetDeferred(_))) {
        if let Some(log) = &attempt.measurement {
            log.deferred();
        }
        attempt.direct = false;
        attempt.declined = true;
        return result;
    }
    attempt.declined = !attempt.started
        && result
            .as_ref()
            .is_err_and(|error| psyche_outlets::usage::declined(error, &attempt.counts));
    result.map_err(|error| Privacy(control.hidden).error(error))
}

// The stream drops first, so even a cancelled send has its final measurement.
struct Attempt<'a> {
    usage: &'a mut Vec<Usage>,
    counts: Usage,
    measurement: Option<crate::drive::receipts::SendGuard<'a>>,
    direct: bool,
    started: bool,
    declined: bool,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let rejected = self.measurement.as_ref().and_then(|m| m.rejected());
        if !rejected.unwrap_or(self.declined) {
            self.usage.push(std::mem::take(&mut self.counts));
        } else if self.direct {
            // Direct private calls keep one slot per send, without rejected counts.
            self.usage.push(Usage::default());
        }
    }
}

async fn receive(
    model: &dyn Model,
    wire: &Wire,
    control: &Control<'_>,
    attempt: &mut Attempt<'_>,
) -> Result<Reply, ModelError> {
    let mut stream = model.send(wire, &control.admission.cancel).await?;
    let mut blocks = vec![];
    let mut preview = String::new();
    loop {
        if control.stopped().is_some() {
            return Err(ModelError::Cancelled);
        }
        let Some(piece) = stream.next().await.transpose()? else {
            return Err(ModelError::Later { after_ms: None });
        };
        if matches!(piece, Piece::End(_)) {
            control.terminal.store(true, Ordering::Relaxed);
        }
        if !matches!(piece, Piece::Usage(_)) {
            control.received.store(true, Ordering::Relaxed);
        }
        if matches!(piece, Piece::Text(_) | Piece::Block(_)) {
            attempt.started = true;
        }
        match piece {
            Piece::Usage(update) => psyche_outlets::usage::merge(&mut attempt.counts, update),
            Piece::Text(piece) => preview.push_str(&piece),
            Piece::Block(block) => {
                match &block {
                    Block::Text(_) | Block::Opaque { .. } | Block::Call { .. } => {}
                    Block::Image { .. } | Block::Result { .. } => return Ok(Reply::Unreadable),
                }
                blocks.push(block);
            }
            Piece::End(Stop::Done) => {
                if blocks
                    .iter()
                    .any(|block| matches!(block, Block::Call { .. }))
                {
                    return Ok(Reply::Unreadable);
                }
                let text = crate::live::visible(&mut blocks, preview);
                return Ok(Reply::Done(text, blocks));
            }
            Piece::End(Stop::Calls) => return Ok(Reply::Calls(blocks)),
            Piece::End(Stop::CutOff) => {
                return Err(ModelError::Later { after_ms: None });
            }
            Piece::End(Stop::Refused) => {
                return Err(ModelError::Refused("provider refused answer".into()));
            }
        }
    }
}
