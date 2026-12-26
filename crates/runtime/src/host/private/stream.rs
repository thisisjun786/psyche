// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::model::*;
use std::sync::atomic::Ordering;

use super::Control;

pub(super) enum Reply {
    Unreadable,
    Calls(Vec<Block>),
    Done(String, Vec<Block>),
}

pub(super) async fn answer(
    model: &dyn Model,
    request: &Request,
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
        None => wire.insert(model.wire(request)?),
    };
    if control.stopped().is_some() {
        return Err(ModelError::Cancelled);
    }
    if let Some(log) = log {
        log.begin(wire, new_request)
            .map_err(|_| ModelError::Fatal("engine receipt unavailable".into()))?;
    }
    let index = usage.len();
    usage.push(Usage::default());
    let mut stream = model.send(wire, &control.admission.cancel).await?;
    let mut blocks = vec![];
    let mut preview = String::new();
    let mut text = String::new();
    let mut final_text = false;
    loop {
        if control.stopped().is_some() {
            return Err(ModelError::Cancelled);
        }
        let Some(piece) = stream.next().await.transpose()? else {
            return Err(ModelError::Later { after_ms: None });
        };
        if !matches!(piece, Piece::Usage(_)) {
            control.received.store(true, Ordering::Relaxed);
        }
        match piece {
            Piece::Usage(update) => merge(&mut usage[index], update),
            Piece::Text(piece) => preview.push_str(&piece),
            Piece::Block(block) => {
                match &block {
                    Block::Text(value) => {
                        final_text = true;
                        text.push_str(value);
                    }
                    Block::Opaque { .. } | Block::Call { .. } => {}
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
                // Deltas are previews when the provider also sends finished blocks.
                if !final_text {
                    text = preview;
                    blocks.push(Block::Text(text.clone()));
                }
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

// Observations are cumulative. A later partial report replaces only fields it names.
fn merge(total: &mut Usage, update: Usage) {
    total.input = update.input.or(total.input);
    total.cache_read = update.cache_read.or(total.cache_read);
    total.cache_write = update.cache_write.or(total.cache_write);
    total.output = update.output.or(total.output);
    total.model = update.model.or_else(|| total.model.take());
    total.account = update.account.or_else(|| total.account.take());
}
