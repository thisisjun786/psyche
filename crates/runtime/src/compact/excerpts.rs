// SPDX-License-Identifier: AGPL-3.0-only
//! Exact words that stay beside a summary, each with the lines it repeats.
use psys_types::{Entry, Item, Note, Shortened, SourceRef};

/// What a cut is about to replace. Withdrawn text is already gone from `items`.
pub struct ExcerptsIn<'a> {
    /// The whole journal. Only items up to `cut` leave the conversation.
    pub items: &'a [Item],
    pub cut: u64,
    /// Room for all the notes together, in characters.
    pub chars: usize,
    /// The source of one part of an item, for `Note::from`.
    pub source: &'a dyn Fn(&Item, usize) -> SourceRef,
}

/// Chooses the notes, most important first. Asked at every cut, because the
/// notes of an earlier one are replaced.
pub type Excerpts = dyn Fn(ExcerptsIn<'_>) -> Vec<Note> + Send + Sync;

/// Keep whole notes that fit in `chars`. One without a source could not be
/// withdrawn, and one that repeats a withdrawn line must not come back.
/// Returns the room left.
pub(crate) fn keep_excerpts(
    summary: &mut Shortened,
    notes: Vec<Note>,
    items: &[Item],
    mut chars: usize,
) -> usize {
    let gone = |source: &SourceRef| {
        items
            .iter()
            .any(|item| matches!(&item.event, Entry::Withdrawn { source: s } if s == source))
    };
    for note in notes {
        let size = note.text.chars().count();
        if note.from.is_empty()
            || note.from.iter().any(gone)
            || note.text.trim().is_empty()
            || size > chars
            || summary.notes.contains(&note)
        {
            continue;
        }
        chars -= size;
        summary.notes.push(note);
    }
    chars
}
