use crate::{Error, Group};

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
        .any(|g| g.protect == Some(crate::Protect::OpenCall))
    {
        return Err(Error::InvalidHistory);
    }
    Ok(prefix)
}
