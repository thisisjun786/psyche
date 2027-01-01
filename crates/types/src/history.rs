// SPDX-License-Identifier: AGPL-3.0-only
//! Immutable journal entries and pure decisions for replay.

use crate::{Entry, Item, Limits, Note, RunId, SessionKey, SourceRef};
use alloc::{string::String, vec::Vec};

/// Call IDs and question item IDs still needed after the cut, in journal order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Anchors {
    pub open_calls: Vec<String>,
    pub unanswered_questions: Vec<u64>,
    pub unknown_outcomes: Vec<String>,
}

/// An appended replacement for the request prefix. Original items stay in the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortened {
    /// Byte ranges in masked output, keyed by result sequence on either side of the cut.
    pub views: Vec<(u64, core::ops::Range<usize>)>,
    /// ID of the last item covered by the summary.
    pub cut: u64,
    /// Exact text sent to the model, including any formatting.
    pub summary: String,
    /// Sources of every note summarized. Withdrawal of any source invalidates the summary.
    pub from: Vec<SourceRef>,
    pub notes: Vec<Note>,
    pub anchors: Anchors,
    pub reason: String,
    /// Whether a request says where `views` leaves something out. It does not
    /// for a record made before it could, so that its requests stay the same.
    pub marked: bool,
}

impl Shortened {
    /// Resolve against earlier journal items, including an uncommitted batch prefix.
    pub fn valid_views(&self, prior: &[Item], staged: &[Item]) -> bool {
        let mut seen = alloc::collections::BTreeSet::new();
        self.views.iter().all(|(seq, range)| {
            let output = [prior, staged].into_iter().find_map(|items| {
                let index = items.binary_search_by_key(seq, |item| item.seq).ok()?;
                Some(&items[index].event)
            });
            seen.insert(*seq)
                && matches!(output,
                Some(Entry::ToolResult { text, .. } | Entry::LateTool { text, .. })
                if text.get(range.clone()).is_some())
        })
    }

    /// Compare against the original cut and its outstanding work. Replay uses the
    /// recorded summary and notes directly, without calling the shortening outlet.
    pub fn matches_cut(&self, cut: u64, anchors: &Anchors) -> bool {
        self.cut == cut && self.anchors == *anchors && !self.reason.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildGrant {
    pub tools: Vec<String>,
    pub folder: String,
    pub limits: Limits,
}

/// Recorded by the parent before opening the child's journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildStarted {
    pub call_id: String,
    pub child: SessionKey,
    pub grant: ChildGrant,
    /// For the product alone. Psyche records it and hands it back when the child ends, and never reads it.
    pub carry: Option<crate::Json>,
    /// Set if the call asked for a model or an effort. None keeps the parent's.
    pub route: Option<ChildRoute>,
    /// What the host tells the child in place of the bare task. None passes the task on.
    pub brief: Option<String>,
}

/// The model settings chosen for a child, recorded before it opens so that a
/// restart or a later call never moves it to another model or connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildRoute {
    pub format: crate::Format,
    pub model: String,
    pub effort: String,
    pub thinking: Option<crate::Json>,
    /// The host's name for a connection other than the parent's.
    pub connection: Option<String>,
    /// What the call asked for and did not get, and why. It is part of the
    /// result that the parent reads.
    pub fallback: Option<String>,
}

/// The first entry in the journal identified by `ChildStarted::child`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildFirst {
    pub parent: SessionKey,
    pub call_id: String,
    pub grant: ChildGrant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildHow {
    Done,
    Failed,
    Blocked,
    Cut,
    Unknown,
}

/// The completion and its tool result are a single parent journal entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSettled {
    pub call_id: String,
    pub how: ChildHow,
    pub result: String,
}

impl ChildGrant {
    /// Folders are resolved by the host against a fixed root before recording.
    /// This lexical check cannot resolve symlinks or authorize filesystem access.
    pub fn is_subset_of(&self, parent: &Self) -> bool {
        fn valid(folder: &str) -> bool {
            !folder.is_empty()
                && !folder.contains(['\0', '\\'])
                && !folder.starts_with("//")
                && !folder.split('/').any(|part| part == "..")
        }
        let child = &self.limits;
        let max = &parent.limits;
        if !valid(&self.folder)
            || !valid(&parent.folder)
            || self.folder.starts_with('/') != parent.folder.starts_with('/')
            || child.turns > max.turns
            || child.retries > max.retries
            || child.deaths > max.deaths
            || child.all_deaths > max.all_deaths
            || child.ms > max.ms
        {
            return false;
        }
        fn components(folder: &str) -> impl Iterator<Item = &str> {
            folder.split('/').filter(|part| !matches!(*part, "" | "."))
        }
        let mut path = components(&self.folder);
        components(&parent.folder).all(|component| path.next() == Some(component))
            && self.tools.iter().all(|tool| parent.tools.contains(tool))
    }
}

impl ChildStarted {
    pub fn first(&self, parent: &SessionKey) -> ChildFirst {
        ChildFirst {
            parent: parent.clone(),
            call_id: self.call_id.clone(),
            grant: self.grant.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildError {
    InvalidIdentity,
    GrantExceeded,
    DuplicateCall,
    DuplicateChild,
    UnknownCall,
    AlreadySettled,
    WrongRun,
    JournalMismatch,
}

/// Only a confirmed empty journal permits launch. A read failure must propagate
/// to the caller before making this decision.
#[derive(Debug, Clone, Copy)]
pub enum ChildJournal<'a> {
    Empty,
    Running(&'a ChildFirst),
    Ended(&'a ChildFirst, ChildHow, &'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ChildRevival<'a> {
    Launch(&'a SessionKey, ChildFirst),
    Resume(&'a SessionKey),
    Settle(ChildSettled),
    Settled(&'a ChildSettled),
}

#[derive(Clone, Debug)]
struct Delegation {
    run: Option<RunId>,
    start: ChildStarted,
    settled: Option<ChildSettled>,
}

/// A child serves one call at a time. A later call can continue it with the grant
/// it opened with, once its last end is certain. Only open calls reserve IDs.
#[derive(Clone, Debug)]
pub struct ChildHistory {
    parent: SessionKey,
    grant: ChildGrant,
    calls: Vec<Delegation>,
}

impl ChildHistory {
    pub fn new(parent: SessionKey, grant: ChildGrant) -> Self {
        Self {
            parent,
            grant,
            calls: Vec::new(),
        }
    }

    /// For a single history without run metadata. Journal writers use `start_in`.
    pub fn start(&mut self, start: ChildStarted) -> Result<(), ChildError> {
        self.register(None, start)
    }

    pub fn start_in(&mut self, run: RunId, start: ChildStarted) -> Result<(), ChildError> {
        self.register(Some(run), start)
    }

    fn register(&mut self, run: Option<RunId>, start: ChildStarted) -> Result<(), ChildError> {
        if start.call_id.trim().is_empty()
            || start.child.name.trim().is_empty()
            || start.child.owner != self.parent.owner
            || start.child == self.parent
        {
            return Err(ChildError::InvalidIdentity);
        }
        if !start.grant.is_subset_of(&self.grant) {
            return Err(ChildError::GrantExceeded);
        }
        for known in &self.calls {
            if known.start.call_id == start.call_id && known.settled.is_none() {
                return Err(ChildError::DuplicateCall);
            }
            // An unknown end may have left something at work.
            if known.start.child == start.child
                && (known.start.grant != start.grant
                    || known
                        .settled
                        .as_ref()
                        .is_none_or(|end| end.how == ChildHow::Unknown))
            {
                return Err(ChildError::DuplicateChild);
            }
        }
        self.calls.push(Delegation {
            run,
            start,
            settled: None,
        });
        Ok(())
    }

    /// Only settles calls registered without run metadata.
    pub fn settle(&mut self, entry: ChildSettled) -> Result<(), ChildError> {
        self.complete(None, entry)
    }

    pub fn settle_in(&mut self, run: RunId, entry: ChildSettled) -> Result<(), ChildError> {
        self.complete(Some(run), entry)
    }

    fn complete(&mut self, run: Option<RunId>, entry: ChildSettled) -> Result<(), ChildError> {
        let call = self
            .calls
            .iter_mut()
            .rfind(|call| call.start.call_id == entry.call_id)
            .ok_or(ChildError::UnknownCall)?;
        if call.run != run {
            return Err(ChildError::WrongRun);
        }
        if call.settled.is_some() {
            return Err(ChildError::AlreadySettled);
        }
        call.settled = Some(entry);
        Ok(())
    }

    pub fn pending(&self) -> impl Iterator<Item = &ChildStarted> {
        self.calls
            .iter()
            .filter_map(|call| call.settled.is_none().then_some(&call.start))
    }

    pub fn pending_in(&self, run: RunId) -> impl Iterator<Item = &ChildStarted> {
        self.calls.iter().filter_map(move |call| {
            (call.run == Some(run) && call.settled.is_none()).then_some(&call.start)
        })
    }

    /// An interim provider result leaves the child open until settlement.
    pub fn has_open(&self, run: RunId) -> bool {
        self.pending_in(run).next().is_some()
    }

    /// How many calls the child of the newest `call_id` served before it. The
    /// child records each call in a run of its own, so a crash between the two
    /// journals can never pass an earlier answer off as the new one.
    pub fn round(&self, call_id: &str) -> Option<u64> {
        let at = self
            .calls
            .iter()
            .rposition(|c| c.start.call_id == call_id)?;
        let child = &self.calls[at].start.child;
        let earlier = self.calls[..at].iter();
        Some(earlier.filter(|c| c.start.child == *child).count() as u64)
    }

    /// Read the journal under `child` for each pending start. A proposed
    /// settlement takes effect only after the parent appends it and calls `settle`.
    pub fn revive(
        &self,
        call_id: &str,
        child: &SessionKey,
        journal: ChildJournal<'_>,
    ) -> Result<ChildRevival<'_>, ChildError> {
        let Delegation { start, settled, .. } = self
            .calls
            .iter()
            .rfind(|call| call.start.call_id == call_id)
            .ok_or(ChildError::UnknownCall)?;
        if child != &start.child {
            return Err(ChildError::JournalMismatch);
        }
        if let Some(entry) = settled {
            return Ok(ChildRevival::Settled(entry));
        }
        // The child's opening names the call that created it.
        let origin = self
            .calls
            .iter()
            .find(|call| call.start.child == start.child)
            .map_or(start, |call| &call.start);
        let first = match journal {
            ChildJournal::Empty if origin != start => return Err(ChildError::JournalMismatch),
            ChildJournal::Empty => {
                return Ok(ChildRevival::Launch(
                    &start.child,
                    start.first(&self.parent),
                ));
            }
            ChildJournal::Running(first) | ChildJournal::Ended(first, ..) => first,
        };
        if first.parent != self.parent
            || first.call_id != origin.call_id
            || first.grant != start.grant
        {
            return Err(ChildError::JournalMismatch);
        }
        if let ChildJournal::Ended(_, how, result) = journal {
            return Ok(ChildRevival::Settle(ChildSettled {
                call_id: start.call_id.clone(),
                how,
                result: result.into(),
            }));
        }
        Ok(ChildRevival::Resume(&start.child))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Owner, Seen};
    use alloc::vec;

    #[test]
    fn shortening_keeps_exact_text_visibility_sources_and_outstanding_work() {
        let anchors = Anchors {
            open_calls: vec!["waiting".into()],
            unanswered_questions: vec![u64::MAX],
            unknown_outcomes: vec!["unconfirmed".into()],
        };
        let notes = vec![Note {
            text: "  keep\nthis\t".into(),
            from: vec![SourceRef {
                id: "source".into(),
                revision: 4,
            }],
            seen: Seen::ModelOnly,
        }];
        let mut item = Shortened {
            views: vec![],
            cut: 42,
            summary: " résumé\r\n".into(),
            from: vec![SourceRef {
                id: "summarized".into(),
                revision: 7,
            }],
            notes: notes.clone(),
            anchors: anchors.clone(),
            reason: "context full".into(),
            marked: true,
        };
        assert!(item.matches_cut(42, &anchors));
        assert_eq!(item.summary.as_bytes(), " résumé\r\n".as_bytes());
        assert_eq!(item.notes, notes);
        assert_eq!(item.from[0].id, "summarized");
        assert_eq!(item.from[0].revision, 7);
        assert!(!item.matches_cut(41, &anchors));
        item.anchors.unknown_outcomes.clear();
        assert!(!item.matches_cut(42, &anchors));
    }

    fn session(name: &str) -> SessionKey {
        SessionKey {
            owner: Owner::new("desk", "reader", "writer").unwrap(),
            name: name.into(),
        }
    }

    fn grant(folder: &str) -> ChildGrant {
        ChildGrant {
            tools: vec!["read".into()],
            folder: folder.into(),
            limits: Limits {
                turns: 6,
                retries: 2,
                deaths: 1,
                all_deaths: 4,
                ms: 500,
            },
        }
    }

    fn start() -> ChildStarted {
        ChildStarted {
            call_id: "call".into(),
            child: session("child"),
            grant: grant("/work/docs"),
            carry: None,
            route: None,
            brief: None,
        }
    }

    fn history() -> ChildHistory {
        ChildHistory::new(session("parent"), grant("/work"))
    }

    #[test]
    fn grant_checks_components_tools_and_every_limit() {
        let parent = grant("/work");
        assert!(parent.is_subset_of(&parent));
        assert!(grant("/work/docs").is_subset_of(&parent));
        for folder in [
            "/worker",
            "/work/../outside",
            "work/docs",
            "",
            "/work/..\\outside",
        ] {
            assert!(!grant(folder).is_subset_of(&parent));
        }
        let mut entry = start();
        entry.grant.tools.push("write".into());
        assert_eq!(history().start(entry), Err(ChildError::GrantExceeded));
        let fields: [fn(&mut Limits) -> &mut u64; 5] = [
            |l| &mut l.turns,
            |l| &mut l.retries,
            |l| &mut l.deaths,
            |l| &mut l.all_deaths,
            |l| &mut l.ms,
        ];
        for field in fields {
            let mut child = start();
            *field(&mut child.grant.limits) += 1;
            assert_eq!(history().start(child), Err(ChildError::GrantExceeded));
        }
    }

    #[test]
    fn revival_reuses_the_recorded_child_on_both_sides_of_first_append() {
        let mut h = history();
        let entry = start();
        h.start(entry.clone()).unwrap();
        let first = entry.first(&session("parent"));
        assert_eq!(
            h.revive("call", &entry.child, ChildJournal::Empty),
            Ok(ChildRevival::Launch(&entry.child, first.clone()))
        );
        assert_eq!(
            h.revive("call", &entry.child, ChildJournal::Running(&first)),
            Ok(ChildRevival::Resume(&entry.child))
        );
        assert_eq!(h.pending().collect::<Vec<_>>(), vec![&entry]);
    }

    #[test]
    fn wrong_owner_child_parent_call_or_grant_cannot_supply_a_result() {
        let mut h = history();
        let mut foreign = start();
        foreign.child.owner = Owner::new("desk", "other", "writer").unwrap();
        assert_eq!(h.start(foreign), Err(ChildError::InvalidIdentity));
        let entry = start();
        h.start(entry.clone()).unwrap();
        let first = entry.first(&session("parent"));
        assert_eq!(
            h.revive("call", &session("other"), ChildJournal::Empty),
            Err(ChildError::JournalMismatch)
        );
        for bad in [
            entry.first(&session("other")),
            ChildFirst {
                call_id: "other".into(),
                ..first.clone()
            },
            ChildFirst {
                grant: grant("/work"),
                ..first
            },
        ] {
            assert_eq!(
                h.revive(
                    "call",
                    &entry.child,
                    ChildJournal::Ended(&bad, ChildHow::Done, "wrong")
                ),
                Err(ChildError::JournalMismatch)
            );
        }
        assert_eq!(h.pending().count(), 1);
    }

    #[test]
    fn ended_child_settles_once_even_if_parent_crashes_before_append() {
        let entry = start();
        let first = entry.first(&session("parent"));
        let journal = ChildJournal::Ended(&first, ChildHow::Unknown, "  no receipt\n");
        let result = ChildSettled {
            call_id: "call".into(),
            how: ChildHow::Unknown,
            result: "  no receipt\n".into(),
        };
        let replay = || {
            let mut h = history();
            h.start(entry.clone()).unwrap();
            h
        };
        assert_eq!(
            history().settle(result.clone()),
            Err(ChildError::UnknownCall)
        );
        let ChildRevival::Settle(proposed) =
            replay().revive("call", &entry.child, journal).unwrap()
        else {
            panic!("ended child must settle");
        };
        assert_eq!(proposed, result);
        // Lose the proposed settlement before it reaches the parent journal.
        let mut h = replay();
        assert_eq!(
            h.revive("call", &entry.child, journal),
            Ok(ChildRevival::Settle(proposed))
        );
        assert_eq!(
            h.start(ChildStarted {
                child: session("other"),
                ..entry.clone()
            }),
            Err(ChildError::DuplicateCall)
        );
        h.settle(result.clone()).unwrap();
        assert_eq!(h.pending().count(), 0);
        assert_eq!(h.settle(result.clone()), Err(ChildError::AlreadySettled));
        assert_eq!(
            h.revive("call", &entry.child, journal),
            Ok(ChildRevival::Settled(&result))
        );
        let mut fresh = entry.clone();
        fresh.child = session("other");
        h.start(fresh.clone()).unwrap();
        assert_eq!(h.pending().collect::<Vec<_>>(), vec![&fresh]);
        // Nobody knows whether this child is still at work.
        assert_eq!(
            h.start(ChildStarted {
                call_id: "other".into(),
                ..entry.clone()
            }),
            Err(ChildError::DuplicateChild)
        );
    }

    #[test]
    fn a_later_call_continues_a_settled_child_under_its_first_opening() {
        let mut h = history();
        let entry = start();
        let again = ChildStarted {
            call_id: "again".into(),
            ..entry.clone()
        };
        let end = |id: &str| ChildSettled {
            call_id: id.into(),
            how: ChildHow::Done,
            result: "one".into(),
        };
        h.start(entry.clone()).unwrap();
        assert_eq!(h.round("call"), Some(0));
        assert_eq!(h.start(again.clone()), Err(ChildError::DuplicateChild));
        h.settle(end("call")).unwrap();
        let mut wider = again.clone();
        wider.grant = grant("/work");
        assert_eq!(h.start(wider), Err(ChildError::DuplicateChild));
        h.start(again.clone()).unwrap();
        assert_eq!((h.round("again"), h.round("none")), (Some(1), None));

        // Its journal still names the call that created it.
        let first = entry.first(&session("parent"));
        assert_eq!(
            h.revive("again", &entry.child, ChildJournal::Running(&first)),
            Ok(ChildRevival::Resume(&entry.child))
        );
        let wrong = again.first(&session("parent"));
        for journal in [ChildJournal::Running(&wrong), ChildJournal::Empty] {
            assert_eq!(
                h.revive("again", &entry.child, journal),
                Err(ChildError::JournalMismatch)
            );
        }
        h.settle(end("again")).unwrap();
        assert_eq!(h.pending().count(), 0);
    }

    #[test]
    fn newest_child_owns_the_reused_id_and_only_its_run_can_settle() {
        let mut h = history();
        let first = start();
        let mut next = first.clone();
        next.child = session("next");
        let a = RunId(0);
        let b = RunId(2);
        let old = ChildSettled {
            call_id: "call".into(),
            how: ChildHow::Unknown,
            result: String::new(),
        };
        h.start_in(a, first.clone()).unwrap();
        assert!(h.has_open(a));
        assert!(!h.has_open(b));
        assert_eq!(h.start_in(b, next.clone()), Err(ChildError::DuplicateCall));
        assert_eq!(h.settle(old.clone()), Err(ChildError::WrongRun));
        h.settle_in(a, old.clone()).unwrap();
        assert!(!h.has_open(a));
        assert_eq!(
            h.start_in(b, first.clone()),
            Err(ChildError::DuplicateChild)
        );
        h.start_in(b, next.clone()).unwrap();
        assert_eq!(h.settle_in(a, old), Err(ChildError::WrongRun));
        assert_eq!(h.pending_in(b).collect::<Vec<_>>(), vec![&next]);
        assert!(!h.has_open(a));
        assert_eq!(
            h.revive("call", &first.child, ChildJournal::Empty),
            Err(ChildError::JournalMismatch)
        );
        let header = next.first(&session("parent"));
        let journal = ChildJournal::Ended(&header, ChildHow::Done, "new");
        let new = ChildSettled {
            call_id: "call".into(),
            how: ChildHow::Done,
            result: "new".into(),
        };
        assert_eq!(
            h.revive("call", &next.child, journal),
            Ok(ChildRevival::Settle(new.clone()))
        );
        h.settle_in(b, new.clone()).unwrap();
        assert_eq!(
            h.revive("call", &next.child, journal),
            Ok(ChildRevival::Settled(&new))
        );
        assert_eq!(h.settle_in(b, new), Err(ChildError::AlreadySettled));
        assert!(!h.has_open(b));
    }
}
