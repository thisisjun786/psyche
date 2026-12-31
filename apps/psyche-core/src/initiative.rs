// SPDX-License-Identifier: AGPL-3.0-only
//! Contact limits come from [`psys_behavior::initiative`]. Psyche Core adds
//! only the draft of a local file, read under a grant and never kept.
use psys_behavior::advice::Change;
pub use psys_behavior::{
    initiative::*,
    speech::{Intent, intent},
};
use psys_outlets::{At, Owner, outlets::SourceRef};
use psys_runtime::host::preview::{Preview, ReadGrant};

/// Read the granted file, make the draft and show it. `None` shows nothing.
pub(crate) fn draft(
    grant: ReadGrant<'_>,
    owner: &Owner,
    change: &Change<'_>,
    show: impl FnOnce(&Owner, Preview<'_>),
) -> Option<SourceRef> {
    grant.preview(
        owner,
        |text, budget| change.draft(text, budget),
        |view| show(owner, view),
    )
}

/// Offer the draft of one edit while the room takes a contact.
pub trait Propose {
    /// No preview is possible without a matching grant and a checked edit.
    /// Supply a trusted, transient local display. A host that copies the
    /// borrowed text to a logger or an external service breaks isolation.
    fn propose(
        &mut self,
        ticket: Pending,
        now: At,
        grant: Option<ReadGrant<'_>>,
        change: Change<'_>,
        show: impl FnOnce(&Owner, Preview<'_>),
    ) -> bool;
}

impl Propose for Contacts {
    fn propose(
        &mut self,
        ticket: Pending,
        now: At,
        grant: Option<ReadGrant<'_>>,
        change: Change<'_>,
        show: impl FnOnce(&Owner, Preview<'_>),
    ) -> bool {
        let Some(grant) = grant else { return false };
        let source = grant.source.clone();
        self.present(ticket, now, &source, |owner| {
            draft(grant, owner, &change, show).is_some()
        })
    }
}
