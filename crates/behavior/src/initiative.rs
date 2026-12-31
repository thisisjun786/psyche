// SPDX-License-Identifier: AGPL-3.0-only
//! Contact limits and backoff for one room. Pure, single-writer state. Share
//! one book across all agents in a product. No method here executes an act or
//! sends an external notification. [`crate::contacts`] keeps it durable.
use crate::advice::Action;
use psys_outlets::{At, Owner, outlets::SourceRef};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    num::NonZeroU64,
    sync::Arc,
};

#[derive(Clone, Copy)]
pub struct Limits {
    pub cap: usize,
    pub window_ms: NonZeroU64,
    pub first_gap_ms: NonZeroU64,
}

/// What the person wants. Only [`Preference::Open`] lets an agent speak first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    #[default]
    Open,
    NotificationsOff,
    Quiet,
    Stopped,
}

/// A one-use ticket. Closing a recipient's queue invalidates all copies
/// of the old generation, even if the recipient later opts in again.
pub struct Pending {
    owner: Owner,
    generation: Arc<()>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub owner: Owner,
    /// Stable ID of an obligation accepted by the core, unique in this room.
    pub promise: String,
    pub due: At,
    pub text: String,
}

#[derive(Default)]
struct Room {
    preference: Preference,
    generation: Arc<()>,
    recent: VecDeque<At>,
    gap: u64,
    revisions: BTreeMap<String, u64>,
    reports: BTreeMap<String, Report>,
}

pub struct Contacts {
    limits: Limits,
    rooms: BTreeMap<(String, String), Room>,
}

fn key(owner: &Owner) -> (String, String) {
    (owner.product().into(), owner.person().into())
}

impl Contacts {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            rooms: BTreeMap::new(),
        }
    }

    pub fn preference(&mut self, owner: &Owner, preference: Preference) {
        let room = self.rooms.entry(key(owner)).or_default();
        if preference != Preference::Open {
            room.generation = Arc::new(());
        }
        room.preference = preference;
    }

    /// Only an ordinary reply resets backoff. It never increases the cap.
    pub fn replied(&mut self, owner: &Owner) {
        if let Some(room) = self.rooms.get_mut(&key(owner))
            && room.preference == Preference::Open
        {
            room.gap = 0;
        }
    }

    pub fn queue(&mut self, owner: &Owner) -> Option<Pending> {
        let room = self.rooms.entry(key(owner)).or_default();
        (room.preference == Preference::Open).then(|| Pending {
            owner: owner.clone(),
            generation: room.generation.clone(),
        })
    }

    /// Check at presentation, so two queued agents cannot spend the last slot.
    fn available(&mut self, ticket: &Pending, now: At) -> Option<&mut Room> {
        let room = self.rooms.get_mut(&key(&ticket.owner))?;
        if !Arc::ptr_eq(&room.generation, &ticket.generation)
            || room.preference != Preference::Open
            || room.recent.back().is_some_and(|last| {
                now.0
                    .checked_sub(last.0)
                    .is_none_or(|delta| delta < room.gap)
            })
        {
            return None;
        }
        // Keep the last cap successful contacts. A failed preview at a
        // later timestamp must not evict history if the clock rolls back.
        let expired = room
            .recent
            .front()
            .is_some_and(|t| now.0 - t.0 >= self.limits.window_ms.get());
        (room.recent.len() < self.limits.cap || expired).then_some(room)
    }

    /// Count a contact that the core has already committed. Replay committed
    /// rows in order to rebuild a book after a restart.
    pub fn restore(&mut self, owner: &Owner, at: At, source: Option<SourceRef>) {
        let limits = self.limits;
        let room = self.rooms.entry(key(owner)).or_default();
        if let Some(source) = source {
            let seen = room.revisions.entry(source.id).or_default();
            *seen = (*seen).max(source.revision);
        }
        room.count(at, limits);
    }

    /// The earliest time another contact fits, or `None` if the room is closed.
    pub fn next(&self, owner: &Owner) -> Option<At> {
        let Some(room) = self.rooms.get(&key(owner)) else {
            return Some(At(0));
        };
        let spaced = room.recent.back().map_or(0, |t| t.0 + room.gap);
        let full = room.recent.len() >= self.limits.cap;
        let freed = room.recent.front().filter(|_| full);
        let freed = freed.map_or(0, |t| t.0 + self.limits.window_ms.get());
        (room.preference == Preference::Open).then_some(At(spaced.max(freed)))
    }

    /// Whether an unanswered contact still holds back the next one.
    pub fn backing_off(&self, owner: &Owner) -> bool {
        self.rooms.get(&key(owner)).is_some_and(|r| r.gap > 0)
    }

    /// Admit the sender's own check-in, preserving its identity and voice.
    pub fn check_in(&mut self, ticket: Pending, now: At) -> Option<Owner> {
        let limits = self.limits;
        self.available(&ticket, now)?.count(now, limits);
        Some(ticket.owner)
    }

    /// Present a draft made from one version of a file, at most once. `show`
    /// reads the file, presents the draft and returns whether it did. It is
    /// called only while the room takes a contact. Retain only the source
    /// watermark and timing, never the draft.
    pub fn present(
        &mut self,
        ticket: Pending,
        now: At,
        source: &SourceRef,
        show: impl FnOnce(&Owner) -> bool,
    ) -> bool {
        let limits = self.limits;
        let Some(room) = self.available(&ticket, now) else {
            return false;
        };
        let known = room.revisions.get(&source.id);
        if known.is_some_and(|&r| r >= source.revision) || !show(&ticket.owner) {
            return false;
        }
        room.revisions.insert(source.id.clone(), source.revision);
        room.count(now, limits);
        true
    }

    /// For accepted obligations only. A muted room still gets its report.
    /// Explicit stop or quiet requests suspend posting, independently of limits.
    pub fn post_report(&mut self, report: &Report, now: At) -> bool {
        let room = self.rooms.entry(key(&report.owner)).or_default();
        if now < report.due
            || report.promise.trim().is_empty()
            || report.text.trim().is_empty()
            || matches!(room.preference, Preference::Stopped | Preference::Quiet)
            || room.reports.contains_key(&report.promise)
        {
            return false;
        }
        room.reports.insert(report.promise.clone(), report.clone());
        true
    }

    pub fn reports(&self, owner: &Owner) -> impl Iterator<Item = &Report> {
        self.rooms
            .get(&key(owner))
            .into_iter()
            .flat_map(|r| r.reports.values())
    }
}

impl Room {
    fn count(&mut self, now: At, limits: Limits) {
        if self.recent.len() == limits.cap {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        self.gap = limits.first_gap_ms.get().max(self.gap.saturating_mul(2));
    }
}

/// Core view of one task's recorded owner. Opening a worker is a separate act.
pub struct Responsibility<'a> {
    task: &'a str,
    owner: Owner,
}

impl<'a> Responsibility<'a> {
    pub fn new(task: &'a str, owner: Owner) -> Self {
        Self { task, owner }
    }

    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    /// Supply the currently registered target only after explicit core acceptance.
    /// The writer must check the previous owner and confirm the exact assignment.
    /// On an uncertain append, reload from the journal before retrying.
    pub fn accept(
        &mut self,
        action: Action<'_>,
        accepted: Option<&Owner>,
        record: impl FnOnce(&str, &Owner, &Owner) -> bool,
    ) -> bool {
        let (Action::ProposeRegisteredDelegation(id), Some(target)) = (action, accepted) else {
            return false;
        };
        if target.agent() != id
            || target == &self.owner
            || target.person() != self.owner.person()
            || target.product() != self.owner.product()
            || self.task.trim().is_empty()
            || !record(self.task, &self.owner, target)
        {
            return false;
        }
        self.owner = target.clone();
        true
    }
}
