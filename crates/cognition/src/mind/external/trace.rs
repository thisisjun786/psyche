// SPDX-License-Identifier: AGPL-3.0-only
//! From a memory back to the originals that it was made from, whichever store holds them.
use super::NAME;
use crate::mind::claim::number;
use psys_outlets::{
    Owner,
    commit::{RecordReader, Unsure},
    original::OriginalRef,
    outlets::SourceRef,
};
use std::collections::{HashSet, VecDeque};

/// The originals behind a memory, nearest first. A source that is an original leads to itself.
/// What no store of originals holds, such as a document in Git, is left out.
///
/// # Errors
/// The seat could not be read.
pub async fn trace(
    seat: &(impl RecordReader + ?Sized),
    owner: &Owner,
    from: &SourceRef,
) -> Result<Vec<OriginalRef>, Unsure> {
    let mut ahead = VecDeque::from([from.clone()]);
    let (mut met, mut found) = (HashSet::new(), vec![]);
    while let Some(source) = ahead.pop_front() {
        if !met.insert(source.clone()) {
            continue;
        }
        if let Some(original) = OriginalRef::of(&source) {
            found.push(original);
        } else if let Some(seq) = number(&source.id) {
            let page = seat.read(NAME, owner, seq.saturating_sub(1), 1).await?;
            let record = page.into_iter().find(|record| record.seq == seq);
            ahead.extend(record.into_iter().flat_map(|r| r.proposal.made_from));
        }
    }
    Ok(found)
}
