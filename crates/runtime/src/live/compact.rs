// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Commit, Error, driver::Driver};
use crate::host::history;
use psyche_model::replay::replay;
use psyche_types::{
    Anchors, Answer, Block, ChildHow, ConversationItem, Entry, Format, How, Item, Request, Reset,
    Role, Shortened, SourceRef, Stop,
};
use std::collections::BTreeSet;

// Work backwards so a long opening cannot crowd out the last exchange.
// Never turn signed blocks, call arguments or images into instructions.
fn extract(messages: &[ConversationItem], hidden: &[String]) -> String {
    let mut remaining = 1024usize;
    let mut excerpts = Vec::new();
    'history: for message in messages.iter().rev() {
        for block in message.blocks.iter().rev() {
            let (label, text) = match block {
                Block::Text(text) => match message.role {
                    Role::User => ("User", text),
                    Role::Assistant => ("Assistant", text),
                },
                Block::Result { text, .. } => ("Result", text),
                Block::Call { .. } | Block::Image { .. } | Block::Opaque { .. } => continue,
            };
            if text.trim().is_empty() {
                continue;
            }
            // An older exchange can predate today's hidden values. Match the
            // whole block while both sides of the excerpt boundary are intact.
            let block = Answer {
                blocks: vec![Block::Text(text.clone())],
                end: None,
                native_stop: None,
            };
            let Some((masked, _)) = psyche_record::mask_answer(&block, hidden) else {
                continue;
            };
            let [Block::Text(text)] = masked.blocks.as_slice() else {
                continue;
            };
            let end = text.floor_char_boundary(remaining.min(256));
            excerpts.push(format!("{label}: {}", &text[..end]));
            remaining = remaining.saturating_sub(end + label.len() + 3);
            if remaining < 16 {
                break 'history;
            }
        }
    }
    if excerpts.is_empty() {
        return "Earlier exchange omitted.".into();
    }
    excerpts.reverse();
    excerpts.join("\n")
}

fn anchors(prefix: &[Item]) -> Anchors {
    let mut anchors = Anchors::default();
    for item in prefix {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        anchors.open_calls.push(id.clone());
                    }
                }
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                anchors.open_calls.retain(|call| call != id);
                if *how == How::Unknown {
                    anchors.unknown_outcomes.push(id.clone());
                }
            }
            Entry::ChildSettled(child) => {
                anchors.open_calls.retain(|call| call != &child.call_id);
                if child.how == ChildHow::Unknown {
                    anchors.unknown_outcomes.push(child.call_id.clone());
                }
            }
            Entry::Question { id, .. } => anchors.unanswered_questions.push(id.0),
            Entry::QuestionClosed { id, .. } => anchors.unanswered_questions.retain(|q| *q != id.0),
            _ => {}
        }
    }
    anchors
}

fn sources(prefix: &[Item]) -> Vec<SourceRef> {
    let mut gone = BTreeSet::new();
    let mut from = BTreeSet::new();
    for item in prefix {
        match &item.event {
            Entry::Withdrawn { source } => {
                gone.insert(source);
            }
            Entry::Shortened(s) => {
                from.extend(&s.from);
                from.extend(s.notes.iter().flat_map(|n| &n.from));
            }
            Entry::Note(_, note) => from.extend(&note.from),
            _ => {}
        }
    }
    from.difference(&gone).copied().cloned().collect()
}

impl Driver {
    pub(super) async fn shorten(&mut self, words: String) -> Result<(), Error> {
        if self.active {
            return Err(Error::Busy);
        }
        let items = self.session.items()?;
        let summary = Shortened {
            views: vec![],
            cut: items.last().ok_or(Error::Missing)?.seq,
            summary: words,
            from: sources(&items),
            notes: vec![],
            anchors: anchors(&items),
            reason: "requested".into(),
        };
        self.outlets().shorten(summary).await?;
        Ok(())
    }

    pub(super) async fn request(&mut self) -> Result<(Format, Request, Option<Reset>), Error> {
        let parts = &self.app.parts;
        history::prepare(
            &mut self.session,
            parts.seat.as_deref().map(|seat| seat as &dyn Commit),
            |part| std::future::ready(Ok(extract(&part, &parts.hidden))),
        )
        .await
        .map_err(|e| Error::Failure(format!("request preparation failed: {e:?}")))
    }

    pub(super) async fn compact(&mut self, attempt: u64) -> Result<bool, Error> {
        if attempt != self.run.attempt {
            return Ok(false);
        }
        let (_, request, _) = self.request().await?;
        let mut items = self.session.items()?;
        let Some(placed) = items
            .iter()
            .rposition(|i| matches!(i.event, Entry::Placed(_)))
        else {
            return Ok(false);
        };
        let Some(cut) = items[..placed].iter().rev().find_map(|i| match &i.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Done) => Some(i.seq),
            _ => None,
        }) else {
            return Ok(false);
        };
        let reason = format!("context too long, attempt {attempt}");
        // PowerOn can repeat Compact after the append but before Compacted.
        if items[placed..].iter().any(|i| {
            i.run == self.session.run()
                && matches!(&i.event, Entry::Shortened(s) if s.cut == cut && s.reason == reason)
        }) {
            return Ok(true);
        }
        let mut prefix = Vec::new();
        for item in &items {
            match &item.event {
                Entry::Shortened(s) if s.cut >= cut => return Ok(false),
                Entry::Withdrawn { .. } | Entry::Shortened(_) => {}
                _ if item.seq > cut => continue,
                _ => {}
            }
            prefix.push(item.clone());
        }
        let key = self.session.key();
        let (_, earlier, _) = replay(key, &prefix)
            .map_err(|e| Error::Failure(format!("cannot replay completed exchange: {e:?}")))?;
        let shortened = Shortened {
            cut,
            summary: extract(&earlier.messages, &self.app.parts.hidden),
            from: sources(&prefix),
            anchors: anchors(&prefix),
            notes: vec![],
            views: vec![],
            reason,
        };
        let last = items.last().ok_or(Error::Missing)?;
        items.push(Item {
            seq: last
                .seq
                .checked_add(1)
                .ok_or(Error::Invalid("sequence exhausted"))?,
            event: Entry::Shortened(shortened.clone()),
            ..*last
        });
        let (_, retry, _) = replay(key, &items)
            .map_err(|e| Error::Failure(format!("invalid shortening: {e:?}")))?;
        if retry.messages.len() >= request.messages.len()
            || retry.messages.last() != request.messages.last()
        {
            return Ok(false);
        }
        self.outlets().shorten(shortened).await?;
        Ok(true)
    }
}
