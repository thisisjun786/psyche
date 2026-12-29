// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Opt-in, single-writer room state. Share one book across all agents in a
//! product. No method here executes an act or sends an external notification.
use psyche_behavior::advice::{Action, Change};
use psyche_outlets::{At, Owner, outlets::SourceRef};
use psyche_runtime::host::preview::{Preview, ReadGrant};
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

#[derive(Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    Open,
    NotificationsOff,
    Quiet,
    Stopped,
}

/// What a message says about being contacted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Stop,
    /// It mentions contact or stopping. Never count it as a welcome reply.
    Unclear,
    Reply,
}

/// Recognize only short, direct requests as a stop. Anything that merely
/// sounds like one leaves the current spacing alone.
pub fn intent(words: &str) -> Intent {
    const STOP: [&str; 14] = [
        "stop checking in",
        "stop contacting me",
        "stop messaging me",
        "stop reaching out",
        "don't check in",
        "do not check in",
        "don't contact me",
        "do not contact me",
        "don't message me",
        "do not message me",
        "연락하지 마",
        "연락하지마",
        "안부 보내지 마",
        "먼저 말 걸지 마",
    ];
    const HINTS: [&str; 10] = [
        "stop",
        "contact",
        "check in",
        "check-in",
        "reach out",
        "leave me",
        "연락",
        "안부",
        "그만",
        "말 걸",
    ];
    let text = words.trim().to_lowercase().replace('\u{2019}', "'");
    let politely = ["please ", "ok, ", "okay, ", "hey, "];
    let plain = politely
        .iter()
        .fold(text.as_str(), |t, p| t.strip_prefix(p).unwrap_or(t));
    // Korean puts the verb last, so the phrase can follow other words.
    let asks = STOP
        .iter()
        .any(|s| plain.starts_with(s) || (!s.is_ascii() && plain.contains(s)));
    let direct = plain.chars().count() <= 60
        && !plain.contains(['?', '"', '\n', '>', '\u{201c}', '\u{300c}']);
    if asks && direct {
        Intent::Stop
    } else if HINTS.iter().any(|hint| text.contains(hint)) {
        Intent::Unclear
    } else {
        Intent::Reply
    }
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

    /// No preview is possible without a matching grant and a checked edit.
    /// Retain only the source watermark and timing, never draft contents.
    /// Supply a trusted, transient local display. A host that copies the
    /// borrowed text to a logger or an external service breaks isolation.
    pub fn propose(
        &mut self,
        ticket: Pending,
        now: At,
        grant: Option<ReadGrant<'_>>,
        change: Change<'_>,
        show: impl FnOnce(&Owner, Preview<'_>),
    ) -> bool {
        let limits = self.limits;
        let Some(grant) = grant else { return false };
        let Some(room) = self.available(&ticket, now) else {
            return false;
        };
        if room
            .revisions
            .get(&grant.source.id)
            .is_some_and(|&r| r >= grant.source.revision)
        {
            return false;
        }
        let Some(source) = grant.preview(
            &ticket.owner,
            |text, budget| change.draft(text, budget),
            |view| show(&ticket.owner, view),
        ) else {
            return false;
        };
        room.revisions.insert(source.id, source.revision);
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
