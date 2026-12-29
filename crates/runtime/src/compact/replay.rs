use super::{Error, Group};
use psyche_types::{Entry, Item, Shortened};

/// The node ID and its inclusive cursor come from the same durable item.
/// A raw receipt can leave a gap between typed sequence numbers.
pub(super) fn latest(items: &[Item]) -> Result<Option<(u64, &Shortened)>, Error> {
    let mut summaries = items.iter().rev().filter_map(|i| match &i.event {
        Entry::Shortened(s) => Some((i.seq, s)),
        _ => None,
    });
    let Some((id, summary)) = summaries.next() else {
        return Ok(None);
    };
    if summary.cut >= id
        || items.binary_search_by_key(&summary.cut, |i| i.seq).is_err()
        || summaries
            .next()
            .is_some_and(|(_, old)| old.cut > summary.cut)
    {
        return Err(Error::InvalidHistory);
    }
    Ok(Some((id, summary)))
}

pub(super) fn ordered<Id: Ord>(groups: &[Group<Id>]) -> Result<(), Error> {
    if groups.windows(2).any(|pair| pair[0].id >= pair[1].id) {
        return Err(Error::InvalidHistory);
    }
    Ok(())
}

/// Replay a recorded frontier against original groups, including later appends.
/// Missing IDs and reversed anchors are corruption, never permission to drop work.
pub fn retained<'a, Id: Ord>(
    groups: &'a [Group<Id>],
    first_kept: &Id,
    anchors: &[Id],
) -> Result<Vec<&'a Group<Id>>, Error> {
    ordered(groups)?;
    let cut = groups
        .binary_search_by(|g| g.id.cmp(first_kept))
        .map_err(|_| Error::InvalidHistory)?;
    let (old, tail) = groups.split_at(cut);
    let mut ids = anchors.iter().peekable();
    let mut kept = Vec::new();
    for group in old {
        if ids.next_if_eq(&&group.id).is_some() {
            kept.push(group);
        } else if group.protect.is_some() {
            return Err(Error::InvalidHistory);
        }
    }
    if ids.next().is_some() {
        return Err(Error::InvalidHistory);
    }
    kept.extend(tail);
    Ok(kept)
}

/// Select a complete prefix of the visible history for a new session.
/// Only copy conversation material. Never transfer grants or pending execution.
pub fn fork<Id: Ord>(groups: &[Group<Id>], through: Id) -> Result<&[Group<Id>], Error> {
    ordered(groups)?;
    let end = groups
        .binary_search_by(|g| g.id.cmp(&through))
        .map_err(|_| Error::InvalidHistory)?;
    let prefix = &groups[..=end];
    if prefix
        .iter()
        .any(|g| g.protect == Some(super::Protect::OpenCall))
    {
        return Err(Error::InvalidHistory);
    }
    Ok(prefix)
}
