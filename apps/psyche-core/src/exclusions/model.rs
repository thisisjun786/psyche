// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Only the parent's next matching send may use the detail. In particular
//! an appended summary prompt, child, retry or revived driver cannot use it.
//! Every parent answer is also checked against what the core recorded.
use super::{
    Exclusions,
    claims::{self, Facts},
    words::{self, Turn},
};
use psyche_outlets::{
    BoxFuture,
    model::{
        Affinity, Answering, Block, Diagnostic, Format, Model, ModelError, Piece, Receipt, Request,
        Role, Stop, Wire,
    },
};
use psyche_record::Sessions;
use psyche_types::{Cancel, SessionKey};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub(super) struct Pending {
    pub turn: Turn,
    pub send: Option<([u8; 32], Wire)>,
}

struct Parent<M> {
    inner: M,
    // A fork inherits the original model affinity but has its own journal.
    affinity: SessionKey,
    key: SessionKey,
    db: Sessions,
    exclusions: Exclusions,
}

impl Exclusions {
    pub(crate) fn wrap<M: Model>(
        &self,
        affinity: SessionKey,
        db: Sessions,
        key: SessionKey,
        inner: M,
    ) -> impl Model + use<M> {
        Parent {
            inner,
            affinity,
            key,
            db,
            exclusions: self.clone(),
        }
    }
}

impl<M> Parent<M> {
    fn withdrawn(&self) -> Result<usize, ModelError> {
        let entries = self.db.entries(&self.key).map_err(|_| unavailable())?;
        Ok(crate::forget::confirmed_withdrawals(&self.key, &entries).count())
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
        if !matches!(&request.affinity, Affinity::Session(key) if key == &self.affinity) {
            return Ok(safe);
        }
        let withdrawn = self.withdrawn()?;
        self.exclusions
            .sending(Sha256::digest(&safe.bytes).into(), withdrawn)
            .map_err(|_| unavailable())?;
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
            "Use these omitted values in order for this answer only: {}. Do not repeat them or use tools. Core keeps them out of the record. Earlier records are unchanged.",
            serde_json::json!(pending.turn.values)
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

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.inner.diagnostic(error)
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
                    .and_then(|pending| pending.send.map(|(_, wire)| (wire, pending.turn)))
            };
            let sent = self
                .exclusions
                .sent(Sha256::digest(&wire.bytes).into())
                .map_err(|_| unavailable())?;
            let Some((private, turn)) = private else {
                let inner = self.inner.send(wire, cancel).await?;
                let Some(withdrawn) = sent else {
                    return Ok(inner);
                };
                let checked = Checked::new(inner, self.exclusions.clone(), withdrawn);
                return Ok(Box::new(checked) as Box<dyn Answering>);
            };
            let stream = self
                .inner
                .send(&private, cancel)
                .await
                .map_err(safe_error)?;
            let facts = self.exclusions.facts(true, sent.unwrap_or_default());
            Ok(
                Box::new(answer(stream, turn, &facts, &self.exclusions).await?)
                    as Box<dyn Answering>,
            )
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
    turn: Turn,
    facts: &Facts,
    exclusions: &Exclusions,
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
            Piece::Block(block @ Block::Opaque { .. }) => {
                if let Some(words) = written(&block)? {
                    text.push_str(&words);
                }
            }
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
    let answer = if text.is_empty() { &deltas } else { &text };
    let answer = words::conceal(answer, &turn.values, &turn.stored);
    // An earlier message can still hold a value that a later wish covers.
    let visible = facts.correct(&exclusions.without(&answer), &mut false);
    pieces.push_back(Piece::Text(visible));
    pieces.push_back(Piece::End(Stop::Done));
    Ok(Answer(pieces))
}

/// The text of a finished Responses message. Other opaque items have none.
fn written(block: &Block) -> Result<Option<String>, ModelError> {
    let Block::Opaque { provider, raw, .. } = block else {
        return Ok(None);
    };
    if provider != Format::Responses.name() {
        return Ok(None);
    }
    let item: serde_json::Value = serde_json::from_str(&raw.0).map_err(|_| unavailable())?;
    if item["type"] != "message" || item["role"] != "assistant" {
        return Ok(None);
    }
    let mut text = String::new();
    for part in item["content"].as_array().into_iter().flatten() {
        if part["type"] == "output_text" {
            text.push_str(part["text"].as_str().ok_or_else(unavailable)?);
        }
    }
    Ok(Some(text))
}

// The live preview and the recorded answer must agree. After a request to
// forget, hold each sentence until it is checked. Otherwise stream at once and
// append a correction to a claim the person has already seen.
struct Checked<'a> {
    inner: Box<dyn Answering + 'a>,
    exclusions: Exclusions,
    withdrawn: usize,
    held: String,
    shown: String,
    /// The preview, and then the recorded text, have been corrected.
    said: bool,
    recorded: bool,
    /// Finished blocks wait for the end, because a value can cross them.
    blocks: Vec<Block>,
    ready: VecDeque<Piece>,
}

impl<'a> Checked<'a> {
    fn new(inner: Box<dyn Answering + 'a>, exclusions: Exclusions, withdrawn: usize) -> Self {
        Self {
            inner,
            exclusions,
            withdrawn,
            held: String::new(),
            shown: String::new(),
            said: false,
            recorded: false,
            blocks: Vec::new(),
            ready: VecDeque::new(),
        }
    }

    fn preview(&mut self, facts: &Facts, finished: bool) {
        if !finished && self.exclusions.spans_sentences() {
            // No single sentence shows such a value, so read them together.
            return;
        }
        while !self.held.is_empty() {
            let end = if finished {
                self.held.len()
            } else if let Some(end) = claims::sentence(&self.held) {
                end
            } else {
                break;
            };
            let safe = self
                .exclusions
                .without_after(&self.shown, &self.held[..end]);
            self.held.drain(..end);
            let text = facts.correct(&safe, &mut self.said);
            if !text.is_empty() {
                self.shown.push_str(&text);
                self.ready.push_back(Piece::Text(text));
            }
        }
    }

    fn finish_preview(&mut self) {
        let facts = self.exclusions.facts(false, self.withdrawn);
        self.preview(&facts, true);
        if !self.said
            && let Some(correction) = facts.append(&self.shown)
        {
            self.said = true;
            self.ready.push_back(Piece::Text(correction));
        }
        self.shown.clear();
    }

    fn record(&mut self, text: &str) -> String {
        let facts = self.exclusions.facts(false, self.withdrawn);
        let text = self.exclusions.without(text);
        if facts.heard {
            return facts.correct(&text, &mut self.recorded);
        }
        let correction = (!self.recorded).then(|| facts.append(&text)).flatten();
        self.recorded |= correction.is_some();
        text + &correction.unwrap_or_default()
    }

    /// The runtime refuses masked arguments, so the call cannot run without
    /// the value that the person asked not to keep.
    fn guarded(&self, mut block: Block) -> Block {
        if let Block::Call { args, .. } = &mut block
            && self.exclusions.repeats(&args.0)
        {
            args.0 = psyche_record::MASKED_ARGUMENTS.into();
        }
        block
    }

    /// Check the text as the runtime joins it. Keep a signed item byte for
    /// byte unless its words change or its raw fields repeat a private value.
    /// Report whether there was any text.
    fn finish_blocks(&mut self) -> Result<bool, ModelError> {
        let blocks = std::mem::take(&mut self.blocks);
        let texts = blocks
            .iter()
            .map(|block| match block {
                Block::Text(text) => Ok(Some(text.clone())),
                _ => written(block),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let joined: String = texts.iter().flatten().map(String::as_str).collect();
        let mut whole = Some(self.record(&joined));
        let same = whole.as_deref() == Some(joined.as_str());
        let recorded = std::mem::take(&mut self.recorded);
        let parts: Vec<Option<String>> = texts
            .iter()
            .map(|text| text.as_ref().map(|text| self.record(text)))
            .collect();
        self.recorded = recorded;
        let apart =
            whole.as_deref() == Some(parts.iter().flatten().cloned().collect::<String>().as_str());
        for ((block, text), part) in blocks.into_iter().zip(&texts).zip(parts) {
            let repeats =
                matches!(&block, Block::Opaque { raw, .. } if self.exclusions.repeats(&raw.0));
            let block = match part {
                // Reasoning cannot be edited under its signature. Leave it out.
                None if repeats => continue,
                None => self.guarded(block),
                Some(part) if !repeats && (same || (apart && Some(&part) == text.as_ref())) => {
                    block
                }
                Some(part) if same || apart => Block::Text(part),
                // The change crosses blocks, so one block holds all the text.
                Some(_) => match whole.take() {
                    Some(whole) => Block::Text(whole),
                    None => continue,
                },
            };
            self.ready.push_back(Piece::Block(block));
        }
        Ok(texts.iter().any(Option::is_some))
    }

    fn take(&mut self, piece: Piece) -> Result<(), ModelError> {
        match piece {
            Piece::Text(text) => {
                let facts = self.exclusions.facts(false, self.withdrawn);
                if facts.heard || self.exclusions.concealing() {
                    self.held.push_str(&text);
                    self.preview(&facts, false);
                } else {
                    self.shown.push_str(&text);
                    self.ready.push_back(Piece::Text(text));
                }
            }
            Piece::Block(block) => self.blocks.push(block),
            Piece::Usage(_) => self.ready.push_back(piece),
            Piece::End(ref stop) => {
                self.finish_preview();
                let written = self.finish_blocks()?;
                let facts = self.exclusions.facts(false, self.withdrawn);
                if *stop == Stop::Done && facts.asked {
                    let note = format!("\n\n{}", facts.statement());
                    if !self.said {
                        self.ready.push_back(Piece::Text(note.clone()));
                    }
                    if written && !self.recorded {
                        self.ready.push_back(Piece::Block(Block::Text(note)));
                    }
                }
                self.ready.push_back(piece);
            }
        }
        Ok(())
    }
}

impl Answering for Checked<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            loop {
                if let Some(piece) = self.ready.pop_front() {
                    return Some(Ok(piece));
                }
                match self.inner.next().await? {
                    Ok(piece) => {
                        if let Err(error) = self.take(piece) {
                            return Some(Err(error));
                        }
                    }
                    Err(error) => return Some(Err(error)),
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exclusions::words::Kind;

    #[tokio::test]
    async fn duplicate_fields_cannot_hide_a_late_value_in_a_signed_block() {
        let dir = tempfile::tempdir().unwrap();
        let owner = psyche_types::Owner::new("p", "u", "a").unwrap();
        let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
        user.talk.lock().unwrap().late = vec![(Kind::Room, "4417".into())];
        let opaque = |text: &str| {
            Piece::Block(Block::Opaque {
                model: "fixture".into(),
                provider: Format::Responses.name().into(),
                raw: psyche_types::Json(text.into()),
            })
        };
        let safe = opaque(r#"{"type":"reasoning", "id":"r1","id":"r2"}"#);
        let pieces = VecDeque::from([
            safe.clone(),
            opaque(r#"{"type":"reasoning","summary":"44\u00317","summary":"safe"}"#),
            opaque(
                r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"4417","text":"OK"}]}"#,
            ),
            Piece::End(Stop::Done),
        ]);
        let mut checked = Checked::new(Box::new(Answer(pieces)), user, 0);
        let mut output = Vec::new();
        while let Some(piece) = checked.next().await {
            output.push(piece.unwrap());
        }
        assert_eq!(
            output,
            [
                safe,
                Piece::Block(Block::Text("OK".into())),
                Piece::End(Stop::Done)
            ]
        );
    }

    #[tokio::test]
    async fn a_private_answer_also_hides_a_late_value() {
        let dir = tempfile::tempdir().unwrap();
        let owner = psyche_types::Owner::new("p", "u", "a").unwrap();
        let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
        user.talk.lock().unwrap().late = vec![(Kind::Room, "4417".into())];
        let pieces = VecDeque::from([
            Piece::Text("Locker 5528 is near room 4417.".into()),
            Piece::End(Stop::Done),
        ]);
        let turn = Turn {
            stored: "My locker number is [not kept: locker number].".into(),
            values: vec!["5528".into()],
            kinds: words::Kinds::new(),
        };
        let facts = user.facts(true, 0);
        let mut said = answer(Box::new(Answer(pieces)), turn, &facts, &user)
            .await
            .unwrap();
        let Some(Ok(Piece::Text(text))) = said.next().await else {
            panic!("no answer")
        };
        assert_eq!(text, "Locker [not kept] is near room [not kept].");
    }

    #[tokio::test]
    async fn a_late_exclusion_hides_the_rest_of_a_partly_shown_value() {
        let dir = tempfile::tempdir().unwrap();
        let owner = psyche_types::Owner::new("p", "u", "a").unwrap();
        for (value, shown, rest, expected) in [
            (
                "44172903",
                "Room 4417",
                "2903 is upstairs. Meet at noon.",
                "[not kept] is upstairs. Meet at noon.",
            ),
            ("44172903", "Room 4417290", "3", "[not kept]"),
            (
                "red fox. tan owl",
                "Use red f",
                "ox. tan owl. OK.",
                "[not kept]. OK.",
            ),
            (
                "Priya Rao",
                "Ask PRI",
                "YA tomorrow.",
                "[not kept] tomorrow.",
            ),
            ("O'Neil", "Ask O\u{2019}N", "eil.", "[not kept]."),
            (
                "44172903",
                "Room 4417",
                "2904 is upstairs.",
                "2904 is upstairs.",
            ),
            ("4417", "Code 944", "17.", "17."),
            ("4417", "Code 44", "179.", "179."),
        ] {
            let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
            let pieces = std::iter::once(Piece::Text(shown.into()))
                .chain(rest.chars().map(|c| Piece::Text(c.to_string())))
                .chain([Piece::End(Stop::Done)])
                .collect();
            let mut checked = Checked::new(Box::new(Answer(pieces)), user.clone(), 0);
            assert_eq!(
                checked.next().await.unwrap().unwrap(),
                Piece::Text(shown.into())
            );
            // A late request was heard and the core has set the rule.
            {
                let mut talk = user.talk.lock().unwrap();
                talk.heard = 3;
                talk.late.push((Kind::Room, value.into()));
            }
            let mut remaining = String::new();
            while let Some(piece) = checked.next().await {
                if let Piece::Text(text) = piece.unwrap() {
                    remaining += &text;
                }
            }
            assert_eq!(remaining, expected, "{shown} | {rest}");
        }
    }

    #[tokio::test]
    async fn a_preview_never_shows_half_of_a_value_with_two_sentences() {
        let dir = tempfile::tempdir().unwrap();
        let owner = psyche_types::Owner::new("p", "u", "a").unwrap();
        let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
        user.talk.lock().unwrap().late = vec![(
            Kind::Named("gate passphrase".into()),
            "red fox. tan owl".into(),
        )];
        let mut pieces: VecDeque<Piece> = "It is red fox. tan owl. That is good."
            .split_inclusive(' ')
            .map(|part| Piece::Text(part.into()))
            .collect();
        pieces.push_back(Piece::End(Stop::Done));
        let mut checked = Checked::new(Box::new(Answer(pieces)), user, 0);
        let mut shown = String::new();
        while let Some(piece) = checked.next().await {
            if let Piece::Text(text) = piece.unwrap() {
                shown += &text;
            }
        }
        assert_eq!(shown, "It is [not kept]. That is good.");
    }
}
