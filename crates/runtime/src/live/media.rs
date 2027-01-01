// SPDX-License-Identifier: AGPL-3.0-only
//! Files of the conversation. The journal and a prepared request hold only
//! references. The originals join right before encoding, always in the same
//! way, so that a repeated request has the same bytes after a restart.
use super::{Error, driver::Driver};
use psys_outlets::{
    media::{Absent, Attachment, Reads, admit, placeholder},
    store::Files,
};
use psys_types::{Block, ConversationItem, Entry, FileRef, ModelError, Request, Role};
use std::collections::HashMap;

/// Put each original that this model takes into the request, and a fixed text
/// in place of any other file.
pub(super) async fn fill(
    request: &mut Request,
    reads: Reads,
    files: Option<&dyn Files>,
) -> Result<(), ModelError> {
    for (at, place) in admit(&mut request.messages, reads) {
        let block = &mut request.messages[at].blocks[place];
        let Block::Media { file, data } = block else {
            continue;
        };
        if data.is_some() {
            continue;
        }
        let loaded = match files {
            // A disk that fails once must not turn a file into text, which
            // would change the request.
            Some(files) => files
                .load(file)
                .await
                .map_err(|_| ModelError::Later { after_ms: None })?,
            None => None,
        };
        match loaded {
            Some(original) => *data = Some(original),
            None => *block = Block::Text(placeholder(file, Absent::Missing)),
        }
    }
    Ok(())
}

impl Driver {
    /// Refuse files that the next request could not carry, before anything is
    /// saved or recorded.
    pub(super) fn check_files(&self, new: &[Attachment]) -> Result<(), Error> {
        if new.is_empty() {
            return Ok(());
        }
        if self.session.files().is_none() {
            return Err(Error::Files("This session cannot keep files.".into()));
        }
        let items = self.session.items()?;
        let model = items.iter().rev().find_map(|item| match &item.event {
            Entry::ModelChanged { model, .. } => Some(model.as_str()),
            Entry::Opened(opening) => Some(opening.model.as_str()),
            _ => None,
        });
        let model = model.ok_or(Error::Invalid("missing opening"))?;
        let reads = self.app.model(self.session.key()).reads(model);
        let new: Vec<_> = new
            .iter()
            .map(|file| FileRef {
                sha256: String::new(),
                size: file.bytes.len() as u64,
                mime: file.mime.clone(),
                name: file.name.clone(),
            })
            .collect();
        reads
            .check(model, &new, self.carried(reads)?)
            .map_err(Error::Files)
    }

    /// Bytes of the originals that the next request carries already. Words
    /// that wait for their turn count as well.
    fn carried(&self, reads: Reads) -> Result<u64, Error> {
        let items = self.session.items()?;
        let gone = crate::host::history::known(items);
        let cut = items.iter().rev().find_map(|item| match &item.event {
            Entry::Shortened(summary) => Some(summary.cut),
            _ => None,
        });
        let placed: HashMap<_, _> = items
            .iter()
            .filter_map(|item| match item.event {
                Entry::Placed(id) => Some((id, item.seq)),
                _ => None,
            })
            .collect();
        let mut messages: Vec<_> = items
            .iter()
            .filter_map(|item| match &item.event {
                Entry::Words(words)
                    if !words.files.is_empty()
                        && !gone.contains(&self.session.line_source(item, 0))
                        && placed
                            .get(&words.id)
                            .is_none_or(|seq| cut.is_none_or(|cut| *seq > cut)) =>
                {
                    let media = words.files.iter().map(|file| Block::Media {
                        file: file.clone(),
                        data: None,
                    });
                    Some(ConversationItem {
                        role: Role::User,
                        blocks: media.collect(),
                    })
                }
                _ => None,
            })
            .collect();
        let kept = admit(&mut messages, reads);
        let size = |&(at, place): &(usize, usize)| match &messages[at].blocks[place] {
            Block::Media { file, .. } => file.size,
            _ => 0,
        };
        Ok(kept.iter().map(size).sum())
    }
}
