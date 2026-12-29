// SPDX-License-Identifier: AGPL-3.0-only
//! Bounded read and temporary presentation. The host grants a specific
//! immutable snapshot, never a path supplied by the proposing engine.
use psyche_outlets::{Owner, outlets::SourceRef};
use std::{
    fs::File,
    io::{Read, Seek},
};

/// The core opens a fresh, read-only snapshot for this owner and revision.
/// Reserve the combined input and output byte budget before granting access.
pub struct ReadGrant<'a> {
    pub owner: &'a Owner,
    pub source: SourceRef,
    pub file: &'a File,
    pub byte_budget: usize,
}

/// The UI may display this borrowed view only during the callback.
/// It is never submitted to a model, journal, memory collector or tool.
pub struct Preview<'a> {
    pub source: &'a SourceRef,
    pub original: &'a str,
    pub draft: &'a str,
}

impl ReadGrant<'_> {
    pub fn preview(
        self,
        owner: &Owner,
        prepare: impl FnOnce(&str, usize) -> Option<String>,
        show: impl FnOnce(Preview<'_>),
    ) -> Option<SourceRef> {
        if owner != self.owner || self.byte_budget == 0 || self.source.id.trim().is_empty() {
            return None;
        }
        let mut file = self.file;
        let meta = file.metadata().ok()?;
        let size = usize::try_from(meta.len()).ok()?;
        if !meta.is_file()
            || size == 0
            || size >= self.byte_budget
            || file.stream_position().ok()? != 0
        {
            return None;
        }
        let mut original = String::new();
        file.take(meta.len() + 1)
            .read_to_string(&mut original)
            .ok()?;
        if original.len() != size || original.trim().is_empty() {
            return None;
        }
        let remaining = self.byte_budget - size;
        let draft = prepare(&original, remaining)?;
        if draft.len() > remaining || draft.trim().is_empty() || draft == original {
            return None;
        }
        show(Preview {
            source: &self.source,
            original: &original,
            draft: &draft,
        });
        Some(self.source)
    }
}
