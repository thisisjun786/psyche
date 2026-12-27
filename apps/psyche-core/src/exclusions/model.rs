// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Only the parent's next matching send may use the detail. In particular
//! an appended summary prompt, child, retry or revived driver cannot use it.
use super::{Exclusions, words::Turn};
use psyche_outlets::{
    BoxFuture,
    model::{
        Affinity, Answering, Block, Format, Model, ModelError, Piece, Receipt, Request, Role, Stop,
        Wire,
    },
};
use psyche_types::{Cancel, SessionKey};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub(super) struct Pending {
    pub turn: Turn,
    pub send: Option<([u8; 32], Wire)>,
}

struct Parent<M> {
    inner: M,
    key: SessionKey,
    exclusions: Exclusions,
}

impl Exclusions {
    pub(crate) fn wrap<M: Model>(&self, key: SessionKey, inner: M) -> impl Model + use<M> {
        Parent {
            inner,
            key,
            exclusions: self.clone(),
        }
    }
}

fn unavailable() -> ModelError {
    ModelError::Fatal("Could not safely process the private answer.".into())
}

impl<M: Model> Model for Parent<M> {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        let mut safe = self.inner.wire_after(request, prior)?;
        if !matches!(&request.affinity, Affinity::Session(key) if key == &self.key) {
            return Ok(safe);
        }
        let mut guard = self.exclusions.pending.lock().map_err(|_| unavailable())?;
        let Some(pending) = guard.as_mut() else {
            return Ok(safe);
        };
        pending.send = None;
        let Some(last) = request.messages.last() else {
            return Ok(safe);
        };
        if last.role != Role::User
            || !last
                .blocks
                .iter()
                .any(|b| matches!(b, Block::Text(t) if t == &pending.turn.stored))
        {
            return Ok(safe);
        }
        let mut private = request.clone();
        private.tools.clear();
        private.messages.last_mut().unwrap().blocks.push(Block::Text(format!(
            "Use these omitted values in order for this answer only: {}. Do not repeat them or use tools. Earlier records are unchanged.",
            pending.turn.values.join(", ")
        )));
        // The receipt may attest only to the prefix common to both requests.
        // Tool declarations also differ, so there is no reusable breakpoint.
        safe.ends.clear();
        pending.send = Some((
            Sha256::digest(&safe.bytes).into(),
            self.inner.wire_after(&private, None)?,
        ));
        Ok(safe)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let private = {
                let mut guard = self.exclusions.pending.lock().map_err(|_| unavailable())?;
                guard
                    .take_if(|pending| {
                        pending.send.as_ref().is_some_and(|(digest, _)| {
                            digest[..] == Sha256::digest(&wire.bytes)[..]
                        })
                    })
                    .and_then(|pending| pending.send.map(|(_, wire)| (wire, pending.turn.values)))
            };
            let Some((private, values)) = private else {
                return self.inner.send(wire, cancel).await;
            };
            let stream = self
                .inner
                .send(&private, cancel)
                .await
                .map_err(safe_error)?;
            Ok(Box::new(answer(stream, values).await?) as Box<dyn Answering>)
        })
    }
}

fn safe_error(error: ModelError) -> ModelError {
    match error {
        ModelError::Cancelled => error,
        _ => ModelError::Fatal("Private answer interrupted. The value was discarded.".into()),
    }
}

// Buffer just this answer. Deltas and final blocks can split the same digits
// differently. Never forward signed payloads, tool arguments or provider IDs.
struct Answer(VecDeque<Piece>);

impl Answering for Answer {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.pop_front().map(Ok) })
    }
}

async fn answer(
    mut stream: Box<dyn Answering + '_>,
    values: Vec<String>,
) -> Result<Answer, ModelError> {
    let mut pieces = VecDeque::new();
    let mut deltas = String::new();
    let mut text = String::new();
    loop {
        match stream
            .next()
            .await
            .ok_or_else(unavailable)?
            .map_err(safe_error)?
        {
            Piece::Usage(mut usage) => {
                usage.model = None;
                usage.account = None;
                pieces.push_back(Piece::Usage(usage));
            }
            Piece::Text(s) => deltas.push_str(&s),
            Piece::Block(Block::Text(s)) => text.push_str(&s),
            Piece::Block(Block::Opaque { provider, raw, .. })
                if provider == Format::Responses.name() =>
            {
                let item: serde_json::Value =
                    serde_json::from_str(&raw.0).map_err(|_| unavailable())?;
                if item["type"] == "message" && item["role"] == "assistant" {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text" {
                            text.push_str(part["text"].as_str().ok_or_else(unavailable)?);
                        }
                    }
                }
            }
            Piece::Block(Block::Opaque { .. }) => {}
            Piece::End(Stop::Done) => break,
            Piece::Block(_) | Piece::End(_) => {
                // The gateway answered. Reject this turn without leaving
                // a private prompt pending for replay after a restart.
                return Err(ModelError::Refused(
                    "Only a text answer is allowed for a detail that is not kept.".into(),
                ));
            }
        }
    }
    let mut mask = psyche_record::StreamingMasker::new(values);
    let mut visible = mask.push(if text.is_empty() { &deltas } else { &text });
    visible.push_str(&mask.finish());
    pieces.push_back(Piece::Text(visible));
    pieces.push_back(Piece::End(Stop::Done));
    Ok(Answer(pieces))
}
