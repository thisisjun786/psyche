// SPDX-License-Identifier: AGPL-3.0-only
//! Keep the branches of a local repository and of one elsewhere in step.
//!
//! A branch only moves forward, on either side. Commits that someone else put
//! there are never pushed over: they are brought here for the caller to merge.
use crate::checkout::{Checkout, PushError, Pushed, SyncError};
use crate::journal::{Act, Ending, Journal, JournalError, Kind};

/// Where one branch stands after [`sync`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Both sides have this commit.
    Same(String),
    /// The other side now has our commit, which adds to what it had.
    Sent {
        before: Option<String>,
        commit: String,
    },
    /// The other side is ahead. Its commit is here now and can be taken in.
    Ahead(String),
    /// Both sides have commits of their own. Nothing was sent. Merge `theirs`,
    /// which is here now, and sync again.
    Apart { ours: String, theirs: String },
    /// The other side said no, and nothing changed there.
    Refused(String),
    /// Nobody knows whether the push arrived. The next [`sync`] asks first.
    Unknown(String),
}

#[derive(Debug, thiserror::Error)]
pub enum MirrorError {
    #[error(transparent)]
    Git(#[from] SyncError),
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The remote confirmed this commit. Only the local receipt failed.
    #[error("sent {commit}, but could not record it: {source}. Reopen the journal and sync again")]
    Sent {
        commit: String,
        source: JournalError,
    },
}

/// Bring `branch` of the local repository and of its remote in step.
///
/// `ours` is the commit of the branch here, or `None` if only the other side
/// has it. `place` names the remote in the journal and must carry no login.
///
/// # Errors
/// [`MirrorError::Sent`] means the push succeeded but its receipt could not
/// be recorded. Other errors mean this call sent nothing. An uncertain push
/// returns [`Standing::Unknown`] and stays open for the next sync.
pub fn sync(
    checkout: &Checkout,
    journal: &mut Journal,
    place: &str,
    branch: &str,
    ours: Option<&str>,
) -> Result<Standing, MirrorError> {
    let theirs = match checkout.remote_head(branch)? {
        Some(_) => Some(checkout.fetch(branch)?),
        None => None,
    };
    // What the other side has now answers what became of an earlier push.
    for (id, act) in journal.unsettled(place) {
        if act.kind != Kind::Push || act.branch != branch {
            continue;
        }
        let arrived = match &theirs {
            Some(theirs) => checkout.holds(theirs, &act.commit)?,
            None => false,
        };
        let how = if arrived {
            Ending::Happened
        } else {
            Ending::DidNotHappen
        };
        journal.end(id, how)?;
    }
    let ours = match (ours, &theirs) {
        (None, None) => return Err(SyncError::Name(branch.into()).into()),
        (None, Some(theirs)) => return Ok(Standing::Ahead(theirs.clone())),
        (Some(ours), Some(theirs)) if ours == theirs => return Ok(Standing::Same(ours.into())),
        (Some(ours), _) => ours,
    };
    if let Some(theirs) = &theirs {
        if checkout.holds(theirs, ours)? {
            return Ok(Standing::Ahead(theirs.clone()));
        }
        if !checkout.holds(ours, theirs)? {
            return Ok(Standing::Apart {
                ours: ours.into(),
                theirs: theirs.clone(),
            });
        }
    }
    let id = journal.begin(Act {
        kind: Kind::Push,
        place: place.into(),
        branch: branch.into(),
        before: theirs.clone(),
        commit: ours.into(),
    })?;
    match checkout.push_commit(ours, branch, theirs.as_deref()) {
        Ok(pushed) => record_sent(journal, id, pushed),
        // Left open on purpose.
        Err(PushError::Unknown(why)) => Ok(Standing::Unknown(why)),
        Err(error) => {
            journal.end(id, Ending::DidNotHappen)?;
            Ok(Standing::Refused(error.to_string()))
        }
    }
}

pub(super) fn record_sent(
    journal: &mut Journal,
    id: u64,
    pushed: Pushed,
) -> Result<Standing, MirrorError> {
    match journal.end(id, Ending::Happened) {
        Ok(()) => Ok(Standing::Sent {
            before: pushed.before,
            commit: pushed.commit,
        }),
        Err(source) => Err(MirrorError::Sent {
            commit: pushed.commit,
            source,
        }),
    }
}
