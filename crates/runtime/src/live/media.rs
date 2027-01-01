// SPDX-License-Identifier: AGPL-3.0-only
//! Files of the conversation. The journal and a prepared request hold only
//! references. The originals join right before encoding, always in the same
//! way, so that a repeated request has the same bytes after a restart.
use super::{Error, driver::Driver};
use psys_outlets::{
    media::{Absent, Reads, admit, describe, estimate, placeholder},
    store::{Files, Hold},
};
use psys_types::{
    Act, ActResult, Attachment, Block, ConversationItem, Entry, FileRef, Message, ModelError,
    Request, Role,
};
use std::collections::HashMap;

const KEEPS_NONE: &str = "This session cannot keep files.";

/// What a record will say of files that no store has yet.
fn unsaved(files: &[Attachment]) -> Vec<FileRef> {
    let named = files.iter().map(|file| FileRef {
        sha256: String::new(),
        size: file.bytes.len() as u64,
        mime: file.mime.clone(),
        name: file.name.clone(),
    });
    named.collect()
}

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
            return Err(Error::Files(KEEPS_NONE.into()));
        }
        let (model, reads) = self.reads()?;
        reads
            .check(&model, &unsaved(new), self.carried(reads)?)
            .map_err(Error::Files)
    }

    /// The current model and what it takes.
    fn reads(&self) -> Result<(String, Reads), Error> {
        let items = self.session.items()?;
        let model = items.iter().rev().find_map(|item| match &item.event {
            Entry::ModelChanged { model, .. } => Some(model.as_str()),
            Entry::Opened(opening) => Some(opening.model.as_str()),
            _ => None,
        });
        let model = model.ok_or(Error::Invalid("missing opening"))?;
        let reads = self.app.model(self.session.key()).reads(model);
        Ok((model.to_owned(), reads))
    }

    /// Save the files that tools returned, so that their results can name
    /// them. One that the next request could not carry stays out, and the
    /// result says why. Commit the hold once the results are recorded.
    pub(super) async fn keep_files(
        &self,
        replies: &mut [(Act, ActResult)],
    ) -> Result<Option<Box<dyn Hold>>, Error> {
        let returns = |(_, result): &(Act, ActResult)| {
            matches!(result, ActResult::Attached { .. })
                || matches!(result, ActResult::Quoted { files, .. } if !files.is_empty())
        };
        if !replies.iter().any(returns) {
            return Ok(None);
        }
        let (model, reads) = self.reads()?;
        let window = self.app.window(self.session.key(), &model);
        let mut held = self.carried(reads)?;
        let mut check = |files: &[FileRef]| {
            // The result of a call in a program is text, and only text.
            if self.app.script.is_some() {
                let names: Vec<_> = files.iter().map(describe).collect();
                return Err(format!(
                    "{}: a program cannot look at it. Call the tool directly.",
                    names.join(", ")
                ));
            }
            reads.check_returned(&model, files, held)?;
            // No summary could make room for it, and a person cannot take back
            // what a tool returned.
            if let Some(file) = files
                .iter()
                .find(|file| window.is_some_and(|window| estimate(file) >= window))
            {
                return Err(format!(
                    "{}: it would fill the whole context of {model}. It was not attached. Use a smaller part of it.",
                    describe(file)
                ));
            }
            held += files.iter().map(|file| file.size).sum::<u64>();
            Ok(())
        };
        // All of them in one go, since a store may keep others out meanwhile.
        let mut new = Vec::new();
        for (_, result) in replies.iter_mut() {
            match result {
                ActResult::Quoted { text, files, .. } if !files.is_empty() => {
                    if let Err(why) = check(files) {
                        files.clear();
                        text.push_str(&format!("\n[{why}]"));
                    }
                }
                ActResult::Attached { files, .. } => {
                    let fits = match self.session.files() {
                        Some(_) => check(&unsaved(files)),
                        None => Err(KEEPS_NONE.into()),
                    };
                    match fits {
                        Ok(()) => new.append(&mut files.clone()),
                        Err(why) => *result = ActResult::Failed(why),
                    }
                }
                _ => {}
            }
        }
        let Some(store) = self.session.files().filter(|_| !new.is_empty()) else {
            return Ok(None);
        };
        // A full disk fails these calls and not the conversation.
        let (mut saved, hold) = store.put(new).await.map_or_else(
            |_| (None, None),
            |(saved, hold)| (Some(saved.into_iter()), Some(hold)),
        );
        for (_, result) in replies {
            let ActResult::Attached { text, files } = result else {
                continue;
            };
            *result = match &mut saved {
                Some(saved) => ActResult::Quoted {
                    text: std::mem::take(text),
                    from: vec![],
                    files: saved.by_ref().take(files.len()).collect(),
                },
                None => ActResult::Failed("Could not save the file of this result.".into()),
            };
        }
        Ok(hold)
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
        let after = |seq| cut.is_none_or(|cut| seq > cut);
        let mut messages: Vec<_> = items
            .iter()
            .filter_map(|item| {
                let files = match &item.event {
                    Entry::Words(Message { id, files, .. })
                        if !gone.contains(&self.session.line_source(item, 0))
                            && placed.get(id).is_none_or(|seq| after(*seq)) =>
                    {
                        files
                    }
                    Entry::ToolResult { from, files, .. } | Entry::LateTool { from, files, .. }
                        if after(item.seq) && !from.iter().any(|line| gone.contains(line)) =>
                    {
                        files
                    }
                    _ => return None,
                };
                let media = files.iter().map(|file| Block::Media {
                    file: file.clone(),
                    data: None,
                });
                (!files.is_empty()).then(|| ConversationItem {
                    role: Role::User,
                    blocks: media.collect(),
                })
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
