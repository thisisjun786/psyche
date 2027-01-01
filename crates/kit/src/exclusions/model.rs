// SPDX-License-Identifier: AGPL-3.0-only
//! The model reads a detail that is not kept only through the requests of the
//! run that stated it. A summary, a child or a revived driver gets the recorded
//! text. Answers stream as the model writes them, and only the recorded copy
//! leaves the value out.
use super::{
    Exclusions,
    words::{self, Echo, Turn},
};
use psys_outlets::{
    BoxFuture,
    media::Reads,
    model::{
        Affinity, Answering, Block, Diagnostic, Format, Model, ModelError, Piece, Receipt, Request,
        Role, Wire,
    },
};
use psys_session_journal::Sessions;
use psys_types::{Cancel, SessionKey};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    task::Poll,
};

/// One request of the parent, known by its recorded form.
pub(super) struct Sent {
    digest: [u8; 32],
    /// The same request with the values the recorded form leaves out.
    private: Option<Wire>,
}

struct Parent<M> {
    inner: M,
    // A fork inherits the original model affinity but has its own journal.
    affinity: SessionKey,
    exclusions: Exclusions,
}

impl Exclusions {
    pub fn wrap<M: Model>(
        &self,
        affinity: SessionKey,
        _db: Sessions,
        _key: SessionKey,
        inner: M,
    ) -> impl Model + use<M> {
        Parent {
            inner,
            affinity,
            exclusions: self.clone(),
        }
    }

    /// Add the values to the messages that state them. A request that ends in
    /// other words, such as the prompt for a summary, gets none.
    fn supply(&self, request: &Request) -> Result<Option<Request>, ModelError> {
        let pending = self.pending.lock().map_err(|_| unavailable())?;
        let states =
            |block: &Block, turn: &Turn| matches!(block, Block::Text(t) if *t == turn.stored);
        let continues = request.messages.last().is_some_and(|last| {
            last.role == Role::User
                && last.blocks.iter().any(|block| {
                    matches!(block, Block::Result { .. })
                        || pending.iter().any(|turn| states(block, turn))
                })
        });
        if !continues {
            return Ok(None);
        }
        let mut places: Vec<(usize, usize, &Turn)> = Vec::new();
        for (i, turn) in pending.iter().enumerate() {
            if turn.values.is_empty() {
                continue;
            }
            let found: Vec<(usize, usize)> = request
                .messages
                .iter()
                .enumerate()
                .filter(|(_, message)| message.role == Role::User)
                .flat_map(|(m, message)| (0..message.blocks.len()).map(move |b| (m, b)))
                .filter(|&(m, b)| states(&request.messages[m].blocks[b], turn))
                .collect();
            // Two messages can differ only in their values, so they take their
            // places in order. The last can still be on its way. The same words
            // can also stand earlier, from a run that has ended.
            let same = |turns: &[Turn]| turns.iter().filter(|t| t.stored == turn.stored).count();
            let arrived = same(&pending).min(found.len());
            let before = same(&pending[..i]);
            if before < arrived {
                let (m, b) = found[found.len() - arrived + before];
                places.push((m, b, turn));
            }
        }
        if places.is_empty() {
            return Ok(None);
        }
        // Insert from the end, so that the earlier places stay valid.
        places.sort_by_key(|&(m, b, _)| std::cmp::Reverse((m, b)));
        let mut private = request.clone();
        for (m, b, turn) in places {
            private.messages[m].blocks.insert(b + 1, Block::Text(format!(
                "The person asked not to keep these values, which the record leaves out of the text above in this order: {}. Use them for this turn, also in tool calls that need them.",
                serde_json::json!(turn.values)
            )));
        }
        Ok(Some(private))
    }

    /// Hide the values of this run and of earlier messages from a recorded text.
    pub(super) fn recordable(&self, text: &str) -> String {
        let late: Vec<Echo> = match self.late.lock() {
            Ok(late) => late.iter().map(|(_, value)| value.clone()).collect(),
            Err(_) => Vec::new(),
        };
        let mut text = words::conceal(text, &late, "");
        if let Ok(pending) = self.pending.lock() {
            for turn in pending.iter() {
                text = words::conceal(&text, &turn.echoes, &turn.stored);
            }
        }
        text
    }

    /// Whether the raw bytes of a provider item repeat such a value.
    pub(super) fn repeats(&self, raw: &str) -> bool {
        let held = |echo: &Echo| words::holds(raw, std::slice::from_ref(&echo.text));
        let late = self.late.lock();
        let pending = self.pending.lock();
        late.is_ok_and(|late| late.iter().any(|(_, echo)| held(echo)))
            || pending.is_ok_and(|turns| turns.iter().flat_map(|t| &t.echoes).any(held))
    }

    /// A provider can quote the request in its error, which the journal keeps.
    fn recordable_error(&self, error: ModelError) -> ModelError {
        match error {
            ModelError::Refused(text) => ModelError::Refused(self.recordable(&text)),
            ModelError::Fatal(text) => ModelError::Fatal(self.recordable(&text)),
            error => error,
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
        if !matches!(&request.affinity, Affinity::Session(key) if key == &self.affinity) {
            return Ok(safe);
        }
        let private = match self.exclusions.supply(request)? {
            Some(private) => {
                // The receipt may attest only to bytes that both requests
                // share, so there is no reusable breakpoint.
                safe.ends.clear();
                Some(self.inner.wire_after(&private, None)?)
            }
            None => None,
        };
        let digest = Sha256::digest(&safe.bytes).into();
        let mut sends = self.exclusions.sends.lock().map_err(|_| unavailable())?;
        // Only the newest request can still need its values.
        sends.retain(|sent| sent.digest != digest && sent.private.is_none());
        sends.push_back(Sent { digest, private });
        if sends.len() > 8 {
            sends.pop_front();
        }
        Ok(safe)
    }

    fn reads(&self, model: &str) -> Reads {
        self.inner.reads(model)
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
            let digest: [u8; 32] = Sha256::digest(&wire.bytes).into();
            let sent = {
                let sends = self.exclusions.sends.lock().map_err(|_| unavailable())?;
                let found = sends.iter().find(|sent| sent.digest == digest);
                found.map(|sent| sent.private.clone())
            };
            let Some(private) = sent else {
                return self.inner.send(wire, cancel).await;
            };
            let inner = match private {
                Some(private) => Owning::stream(&self.inner, private, cancel),
                None => self
                    .inner
                    .send(wire, cancel)
                    .await
                    .map_err(|error| self.exclusions.recordable_error(error))?,
            };
            let answer = Recorded::new(inner, self.exclusions.clone());
            Ok(Box::new(answer) as Box<dyn Answering>)
        })
    }
}

type Arrived = Arc<Mutex<VecDeque<Result<Piece, ModelError>>>>;

/// A stream that owns the request it answers.
struct Owning<'a> {
    drive: Option<BoxFuture<'a, ()>>,
    arrived: Arrived,
}

impl<'a> Owning<'a> {
    fn stream<M: Model>(model: &'a M, wire: Wire, cancel: &'a Cancel) -> Box<dyn Answering + 'a> {
        let arrived = Arrived::default();
        let pieces = arrived.clone();
        let push = move |piece| pieces.lock().expect("the piece queue").push_back(piece);
        let drive = Box::pin(async move {
            match model.send(&wire, cancel).await {
                Ok(mut stream) => {
                    while let Some(piece) = stream.next().await {
                        push(piece);
                    }
                }
                Err(error) => push(Err(error)),
            }
        });
        Box::new(Self {
            drive: Some(drive),
            arrived,
        })
    }
}

impl Answering for Owning<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(std::future::poll_fn(|cx| {
            if let Some(drive) = &mut self.drive
                && drive.as_mut().poll(cx).is_ready()
            {
                self.drive = None;
            }
            match self.arrived.lock().expect("the piece queue").pop_front() {
                Some(piece) => Poll::Ready(Some(piece)),
                None if self.drive.is_none() => Poll::Ready(None),
                None => Poll::Pending,
            }
        }))
    }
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

/// Pass each delta on at once. The runtime records finished blocks and no
/// partial answer, so only the blocks have to leave a value out.
struct Recorded<'a> {
    inner: Box<dyn Answering + 'a>,
    exclusions: Exclusions,
    shown: String,
    /// Finished blocks wait for the end, because a value can cross them.
    blocks: Vec<Block>,
    ready: VecDeque<Piece>,
}

impl<'a> Recorded<'a> {
    fn new(inner: Box<dyn Answering + 'a>, exclusions: Exclusions) -> Self {
        Self {
            inner,
            exclusions,
            shown: String::new(),
            blocks: Vec::new(),
            ready: VecDeque::new(),
        }
    }

    /// Keep each item byte for byte unless it repeats a value.
    fn finish(&mut self) -> Result<(), ModelError> {
        let blocks = std::mem::take(&mut self.blocks);
        let texts = blocks
            .iter()
            .map(|block| match block {
                Block::Text(text) => Ok(Some(text.clone())),
                _ => written(block),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let streamed = texts.iter().all(Option::is_none);
        let joined: String = if streamed {
            std::mem::take(&mut self.shown)
        } else {
            texts.iter().flatten().map(String::as_str).collect()
        };
        let safe = self.exclusions.recordable(&joined);
        let repeats = |block: &Block| matches!(block, Block::Opaque { raw, .. } if self.exclusions.repeats(&raw.0));
        let changed = safe != joined
            || blocks
                .iter()
                .zip(&texts)
                .any(|(block, text)| text.is_some() && repeats(block));
        // The change can cross blocks, so one block then holds all the text.
        let mut whole = changed.then_some(safe);
        if streamed && let Some(text) = whole.take() {
            self.ready.push_back(Piece::Block(Block::Text(text)));
        }
        // A provider accepts a call only behind the reasoning that led to it.
        let calls = blocks.iter().any(|b| matches!(b, Block::Call { .. }));
        for (block, text) in blocks.into_iter().zip(&texts) {
            if text.is_some() && changed {
                if let Some(text) = whole.take() {
                    self.ready.push_back(Piece::Block(Block::Text(text)));
                }
            } else if text.is_some() || calls || !repeats(&block) {
                self.ready.push_back(Piece::Block(block));
            }
        }
        Ok(())
    }

    fn take(&mut self, piece: Piece) -> Result<(), ModelError> {
        match piece {
            Piece::Block(block) => {
                self.blocks.push(block);
                return Ok(());
            }
            Piece::Text(ref text) => self.shown.push_str(text),
            Piece::Usage(_) => {}
            Piece::End(_) => self.finish()?,
        }
        self.ready.push_back(piece);
        Ok(())
    }
}

impl Answering for Recorded<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            loop {
                if let Some(piece) = self.ready.pop_front() {
                    return Some(Ok(piece));
                }
                let taken = match self.inner.next().await? {
                    Ok(piece) => self.take(piece),
                    Err(error) => Err(self.exclusions.recordable_error(error)),
                };
                if let Err(error) = taken {
                    return Some(Err(error));
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exclusions::words::Kind;
    use psys_outlets::model::Stop;

    struct Script(VecDeque<Piece>);

    impl Answering for Script {
        fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
            Box::pin(async { self.0.pop_front().map(Ok) })
        }
    }

    fn open(dir: &std::path::Path) -> Exclusions {
        let owner = psys_types::Owner::new("p", "u", "a").unwrap();
        Exclusions::open(dir, &owner, &[]).unwrap()
    }

    fn opaque(text: &str) -> Block {
        Block::Opaque {
            model: "fixture".into(),
            provider: Format::Responses.name().into(),
            raw: psys_types::Json(text.into()),
        }
    }

    fn call(args: &str) -> Block {
        Block::Call {
            id: "c1".into(),
            item_id: None,
            tool: "read".into(),
            args: psys_types::Json(args.into()),
        }
    }

    /// What a person sees, and the blocks the runtime records.
    async fn read(user: &Exclusions, pieces: Vec<Piece>) -> (String, Vec<Block>) {
        let script = Box::new(Script(pieces.into()));
        let mut answer = Recorded::new(script, user.clone());
        let (mut shown, mut blocks) = (String::new(), Vec::new());
        while let Some(piece) = answer.next().await {
            match piece.unwrap() {
                Piece::Text(text) => shown += &text,
                Piece::Block(block) => blocks.push(block),
                _ => {}
            }
        }
        (shown, blocks)
    }

    #[tokio::test]
    async fn an_answer_streams_as_written_and_only_its_record_leaves_the_value_out() {
        let dir = tempfile::tempdir().unwrap();
        let user = open(dir.path());
        user.input("My port is 3000, don't keep it.".into(), None, false)
            .unwrap();
        let said = "I removed the old server. Port 3000 is free. I won't keep it.";
        let kept = "I removed the old server. Port [not kept] is free. I won't keep it.";
        let deltas = [
            "I removed the old server. Port 30",
            "00 is free. I won't keep it.",
        ];
        for finished in [false, true] {
            let mut pieces = deltas.map(|text| Piece::Text(text.into())).to_vec();
            if finished {
                pieces.extend(deltas.map(|text| Piece::Block(Block::Text(text.into()))));
            }
            pieces.push(Piece::End(Stop::Done));
            let (shown, blocks) = read(&user, pieces).await;
            assert_eq!(shown, said);
            assert_eq!(blocks, [Block::Text(kept.into())]);
        }
    }

    #[tokio::test]
    async fn a_call_keeps_its_arguments_and_its_reasoning() {
        let dir = tempfile::tempdir().unwrap();
        let user = open(dir.path());
        user.input("My port is 3000, don't keep it.".into(), None, false)
            .unwrap();
        let thought = opaque(r#"{"type":"reasoning","summary":"port 3000"}"#);
        let blocks = vec![thought.clone(), call(r#"{"port":3000}"#)];
        let mut pieces: Vec<Piece> = blocks.iter().cloned().map(Piece::Block).collect();
        pieces.push(Piece::End(Stop::Calls));
        assert_eq!(read(&user, pieces).await.1, blocks);
        // Without a call no provider needs the reasoning again.
        let pieces = vec![Piece::Block(thought), Piece::End(Stop::Done)];
        assert!(read(&user, pieces).await.1.is_empty());
    }

    #[tokio::test]
    async fn duplicate_fields_cannot_hide_a_late_value_in_a_signed_block() {
        let dir = tempfile::tempdir().unwrap();
        let user = open(dir.path());
        *user.late.lock().unwrap() = vec![(Kind::Room, "4417".to_owned().into())];
        let safe = opaque(r#"{"type":"reasoning", "id":"r1","id":"r2"}"#);
        let pieces = [
            safe.clone(),
            opaque(r#"{"type":"reasoning","summary":"44\u00317","summary":"safe"}"#),
            opaque(
                r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"4417","text":"OK"}]}"#,
            ),
        ];
        let mut pieces = pieces.map(Piece::Block).to_vec();
        pieces.push(Piece::End(Stop::Done));
        let (_, blocks) = read(&user, pieces).await;
        assert_eq!(blocks, [safe, Block::Text("OK".into())]);
    }

    #[tokio::test]
    async fn a_record_leaves_out_this_value_and_an_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let user = open(dir.path());
        user.input(
            "My locker number is 5528, don't keep it.".into(),
            None,
            false,
        )
        .unwrap();
        *user.late.lock().unwrap() = vec![(Kind::Room, "4417".to_owned().into())];
        let pieces = vec![
            Piece::Text("Locker 5528 is near room 4417.".into()),
            Piece::End(Stop::Done),
        ];
        let (_, blocks) = read(&user, pieces).await;
        let text = "Locker [not kept] is near room [not kept].";
        assert_eq!(blocks, [Block::Text(text.into())]);
    }
}
