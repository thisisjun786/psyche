// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One durable room per person, shared by every agent and process of a
//! product. The limits come from the host. Each contact is counted in the
//! commit seat before anyone sees it.
use super::log::{ATTEMPTS, BUSY, ENGINE, Log, Row, UNAVAILABLE};
use crate::{
    exclusions::Exclusions,
    initiative::{self, Intent, Limits, Pending, Preference},
    live::{Wall, judgments::Route},
    protocol::{ContactPreference, Event, ReportView},
    seat::AppSeat,
    session::Input,
};
use psyche_behavior::advice::{Action, Change};
use psyche_model::Clock;
use psyche_runtime::host::preview::ReadGrant;
use psyche_types::{At, Cancel, Owner, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::{NonZeroU64, NonZeroUsize},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{SyncSender, TrySendError},
    },
    time::Duration,
};
use tokio::sync::Notify;

const CONTACT: &str = "pieria_contact";
const PREFERENCE: &str = "pieria_preference";
const REPLY: &str = "pieria_reply";
const CHECK_IN: &str = "pieria_check_in";
const DROPPED: &str = "pieria_dropped";
const PROMISE: &str = "pieria_promise";
const REPORT: &str = "pieria_report";
/// Another process can add work, so look again even without a local wake.
const POLL_MS: u64 = 15_000;
const TEXT_CHARS: usize = 4_000;

/// Product policy from the trusted launcher. There are no default limits:
/// nobody has measured yet how often is too often.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    cap: NonZeroUsize,
    window_ms: NonZeroU64,
    first_gap_ms: NonZeroU64,
    /// Local start and end, such as `["22:00", "08:00"]`.
    #[serde(default)]
    quiet: Option<[String; 2]>,
    /// Minutes east of UTC where the host cannot tell.
    #[serde(default)]
    utc_offset_min: Option<i32>,
    #[serde(default)]
    check_ins: bool,
    /// Bytes one draft may read and produce. Without it no file is opened.
    #[serde(default)]
    draft_bytes: usize,
}

fn minute(clock: &str) -> Option<u32> {
    let (hour, minute) = clock.split_once(':')?;
    let part = |s: &str, end| {
        (s.len() == 2)
            .then(|| s.parse::<u32>().ok())
            .flatten()
            .filter(|n| *n < end)
    };
    Some(part(hour, 24)? * 60 + part(minute, 60)?)
}

impl Policy {
    pub fn parse(raw: &str) -> Option<Self> {
        let policy: Self = serde_json::from_str(raw).ok()?;
        let clocks = policy.quiet.iter().flatten();
        (clocks.clone().all(|c| minute(c).is_some())
            && policy.quiet.as_ref().is_none_or(|[a, b]| a != b)
            && policy.draft_bytes <= 262_144
            && policy
                .utc_offset_min
                .is_none_or(|n| (-1440..=1440).contains(&n)))
        .then_some(policy)
    }

    fn quiet_at(&self, now: At) -> bool {
        let Some([start, end]) = &self.quiet else {
            return false;
        };
        let (Some(start), Some(end)) = (minute(start), minute(end)) else {
            return true;
        };
        // Without a time zone nobody knows whether the person is asleep.
        let Some(offset) = self
            .utc_offset_min
            .or_else(|| psyche_record::utc_offset_min(now))
        else {
            return true;
        };
        let minutes = (now.0 / 60_000) as i64 + i64::from(offset);
        let at = minutes.rem_euclid(1440) as u32;
        if start < end {
            (start..end).contains(&at)
        } else {
            at >= start || at < end
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedContact {
    agent: String,
    /// The check-in this presented, if any.
    check_in: Option<u64>,
    /// The offered file and version, without any of its text.
    source: Option<(String, u64)>,
}

#[derive(Serialize, Deserialize)]
struct SavedPreference {
    preference: ContactPreference,
}

#[derive(Serialize, Deserialize)]
struct SavedText {
    agent: String,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Dropped {
    check_in: u64,
    reason: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedPromise {
    promise: String,
    agent: String,
    due: u64,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Posted {
    promise: String,
}

struct Waiting {
    ticket: Pending,
    text: String,
    agent: String,
    since: At,
}

struct Room {
    latest: u64,
    book: initiative::Contacts,
    preference: ContactPreference,
    waiting: BTreeMap<u64, Waiting>,
    /// Texts that will never be sent.
    stale: BTreeSet<u64>,
    promises: BTreeMap<String, SavedPromise>,
    posted: BTreeSet<String>,
}

pub(crate) struct Contacts {
    log: Log,
    agent: Owner,
    policy: Policy,
    folder: PathBuf,
    may_read: bool,
    exclusions: Exclusions,
    judge: Option<Arc<Route>>,
    wake: Notify,
}

fn preference(value: ContactPreference) -> Preference {
    match value {
        ContactPreference::Open => Preference::Open,
        ContactPreference::NotificationsOff => Preference::NotificationsOff,
        ContactPreference::Quiet => Preference::Quiet,
        ContactPreference::Stopped => Preference::Stopped,
    }
}

impl Contacts {
    pub fn new(
        seat: Arc<dyn AppSeat>,
        agent: Owner,
        policy: Policy,
        (folder, may_read): (PathBuf, bool),
        exclusions: Exclusions,
        judge: Option<Arc<Route>>,
    ) -> Self {
        let owner = Owner::new(agent.product(), agent.person(), "room").expect("fixed agent");
        Self {
            log: Log { seat, owner },
            agent,
            policy,
            folder,
            may_read,
            exclusions,
            judge,
            wake: Notify::new(),
        }
    }

    pub async fn open(&self) -> Result<(), &'static str> {
        self.log.seat.start(ENGINE).await.map_err(|_| UNAVAILABLE)?;
        self.load().await.map(drop)
    }

    fn member(&self, agent: &str) -> Result<Owner, &'static str> {
        Owner::new(self.agent.product(), self.agent.person(), agent).ok_or("invalid agent")
    }

    /// Replay the room through the same rules that admit a new contact.
    async fn load(&self) -> Result<Room, &'static str> {
        const DAMAGED: &str = "Contact records are damaged.";
        fn read<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, &'static str> {
            serde_json::from_str(text).map_err(|_| DAMAGED)
        }
        let saved = self.log.read().await?;
        let mut room = Room {
            latest: saved.latest,
            book: initiative::Contacts::new(Limits {
                cap: self.policy.cap.get(),
                window_ms: self.policy.window_ms,
                first_gap_ms: self.policy.first_gap_ms,
            }),
            preference: ContactPreference::Open,
            waiting: BTreeMap::new(),
            stale: BTreeSet::new(),
            promises: BTreeMap::new(),
            posted: BTreeSet::new(),
        };
        for row in saved.rows {
            let (text, at) = (&row.proposal.body.0, row.proposal.at);
            match row.proposal.kind.as_str() {
                CONTACT => {
                    let contact: SavedContact = read(text)?;
                    let source = contact
                        .source
                        .map(|(id, revision)| SourceRef { id, revision });
                    room.book.restore(&self.agent, at, source);
                    if let Some(seq) = contact.check_in
                        && room.waiting.remove(&seq).is_some()
                    {
                        room.stale.insert(seq);
                    }
                }
                PREFERENCE => {
                    room.preference = read::<SavedPreference>(text)?.preference;
                    room.book
                        .preference(&self.agent, preference(room.preference));
                    if room.preference != ContactPreference::Open {
                        // Opening the room again never revives these.
                        let gone = std::mem::take(&mut room.waiting);
                        room.stale.extend(gone.into_keys());
                    }
                }
                REPLY => room.book.replied(&self.agent),
                CHECK_IN => {
                    let SavedText { agent, text } = read(text)?;
                    match room.book.queue(&self.member(&agent)?) {
                        Some(ticket) => {
                            let since = at;
                            let waiting = Waiting {
                                ticket,
                                text,
                                agent,
                                since,
                            };
                            room.waiting.insert(row.seq, waiting);
                        }
                        None => {
                            room.stale.insert(row.seq);
                        }
                    }
                }
                DROPPED => {
                    let seq = read::<Dropped>(text)?.check_in;
                    if room.waiting.remove(&seq).is_some() {
                        room.stale.insert(seq);
                    }
                }
                PROMISE => {
                    let promise: SavedPromise = read(text)?;
                    room.promises.insert(promise.promise.clone(), promise);
                }
                REPORT => {
                    room.posted.insert(read::<Posted>(text)?.promise);
                }
                _ => {}
            }
        }
        Ok(room)
    }

    async fn settled(&self) -> Result<Room, &'static str> {
        let mut room = self.load().await?;
        for seq in std::mem::take(&mut room.stale) {
            self.log.retire(seq).await?;
        }
        Ok(room)
    }

    /// Decide against the current room and write, or read it again.
    async fn commit<T>(
        &self,
        mut decide: impl FnMut(&mut Room) -> Result<(Option<Row>, T), &'static str>,
    ) -> Result<T, &'static str> {
        for _ in 0..ATTEMPTS {
            let mut room = self.load().await?;
            let (row, value) = decide(&mut room)?;
            let Some(row) = row else { return Ok(value) };
            if self.log.append(room.latest, vec![row]).await?.is_some() {
                return Ok(value);
            }
        }
        Err(BUSY)
    }

    pub async fn view(&self, id: u64) -> Result<Event, &'static str> {
        let room = self.settled().await?;
        Ok(Event::Contacts {
            id,
            preference: room.preference,
            waiting: room.waiting.len() as u64,
            promised: (room.promises.len() - room.posted.len()) as u64,
            reports: room
                .posted
                .iter()
                .filter_map(|name| room.promises.get(name))
                .map(|p| ReportView {
                    promise: p.promise.clone(),
                    agent: p.agent.clone(),
                    due_ms: p.due,
                    text: self.shown(&p.text),
                })
                .collect(),
        })
    }

    pub async fn prefer(&self, value: ContactPreference) -> Result<(), &'static str> {
        self.commit(|room| {
            let row = Row::new(PREFERENCE, &SavedPreference { preference: value });
            Ok(((room.preference != value).then_some(row), ()))
        })
        .await?;
        self.wake.notify_one();
        self.settled().await.map(drop)
    }

    /// Read the person's words before the model does. A request to stop is
    /// not a reply, and an unclear one does not bring the next contact closer.
    /// Returns whether it closed the room.
    pub async fn heard(&self, words: &str) -> Result<bool, &'static str> {
        match initiative::intent(words) {
            Intent::Stop => {
                self.prefer(ContactPreference::Stopped).await?;
                Ok(true)
            }
            Intent::Unclear => Ok(false),
            Intent::Reply => {
                self.commit(|room| {
                    let owed = room.book.backing_off(&self.agent);
                    Ok((owed.then(|| Row::new(REPLY, &serde_json::json!({}))), false))
                })
                .await
            }
        }
    }

    fn checked(&self, text: &str) -> Result<String, &'static str> {
        if text.chars().count() > TEXT_CHARS {
            return Err("Text too long.");
        }
        if self.exclusions.receipt(text.into()).as_deref() != Some(text) {
            return Err("An exclusion covers this text. Nothing was saved.");
        }
        Ok(text.into())
    }

    /// A promise stays due even if the person has excluded some of its words
    /// since. Leave those out, or all of them if the filter is unavailable.
    fn shown(&self, text: &str) -> String {
        self.exclusions
            .receipt(text.into())
            .unwrap_or_else(|| "The text of this report is unavailable.".into())
    }

    pub async fn promise(
        &self,
        id: u64,
        promise: &str,
        due: u64,
        text: &str,
    ) -> Result<Event, &'static str> {
        let saved = SavedPromise {
            promise: self.checked(promise)?,
            agent: self.agent.agent().into(),
            due,
            text: self.checked(text)?,
        };
        self.commit(|room| match room.promises.get(&saved.promise) {
            Some(old) if *old == saved => Ok((None, ())),
            Some(_) => Err("This promise already exists with other terms."),
            None => Ok((Some(Row::new(PROMISE, &saved)), ())),
        })
        .await?;
        self.wake.notify_one();
        self.view(id).await
    }

    pub async fn check_in(&self, id: u64, text: &str) -> Result<Event, &'static str> {
        if !self.policy.check_ins {
            return Ok(held(id, "check_ins_off"));
        }
        let saved = SavedText {
            agent: self.agent.agent().into(),
            text: self.checked(text)?,
        };
        let queued = self
            .commit(|room| {
                if room.preference != ContactPreference::Open {
                    return Ok((None, false));
                }
                Ok((Some(Row::new(CHECK_IN, &saved)), true))
            })
            .await?;
        if !queued {
            return Ok(held(id, "contact_closed"));
        }
        self.wake.notify_one();
        self.view(id).await
    }

    /// Ask the dedicated judge, if the product has one, whether speaking up
    /// fits now. Silence, doubt and an outage all mean no.
    async fn welcome(&self, evidence: &str) -> Result<(), String> {
        let Some(judge) = &self.judge else {
            return Ok(());
        };
        match judge.contact(evidence).await {
            Some((Action::Reply, _)) => Ok(()),
            Some((_, reason)) => Err(format!("{reason:?}").to_lowercase()),
            None => Err("unavailable".into()),
        }
    }

    pub async fn offer(
        &self,
        id: u64,
        path: &str,
        before: &str,
        after: &str,
    ) -> Result<Event, &'static str> {
        if self.policy.draft_bytes == 0 || !self.may_read {
            return Ok(held(id, "not_allowed"));
        }
        for text in [path, before, after] {
            self.checked(text)?;
        }
        if self.policy.quiet_at(Wall.now()) {
            return Ok(held(id, "quiet_hours"));
        }
        let room = self.load().await?;
        if room.preference != ContactPreference::Open {
            return Ok(held(id, "contact_closed"));
        }
        if room.book.next(&self.agent).is_none_or(|at| at > Wall.now()) {
            return Ok(held(id, "limit"));
        }
        let evidence =
            format!("Offer a draft that changes {path:?} by replacing {before:?} with {after:?}.");
        if let Err(reason) = self.welcome(&evidence).await {
            return Ok(held(id, &reason));
        }
        let invalid = || "Choose a text file in the session directory.";
        let full = self
            .folder
            .join(path)
            .canonicalize()
            .map_err(|_| invalid())?;
        if !full.starts_with(&self.folder) || !full.is_file() {
            return Err(invalid());
        }
        let source = SourceRef {
            id: format!(
                "file/{}",
                base16ct::lower::encode_string(&Sha256::digest(
                    full.as_os_str().as_encoded_bytes()
                ))
            ),
            revision: full
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .ok_or_else(invalid)?,
        };
        self.commit(|room| {
            let now = Wall.now();
            // Judging and earlier attempts took time.
            if self.policy.quiet_at(now) {
                return Ok((None, held(id, "quiet_hours")));
            }
            let Some(ticket) = room.book.queue(&self.agent) else {
                return Ok((None, held(id, "contact_closed")));
            };
            if room.book.next(&self.agent).is_none_or(|at| at > now) {
                return Ok((None, held(id, "limit")));
            }
            let file = std::fs::File::open(&full).map_err(|_| invalid())?;
            let grant = ReadGrant {
                owner: &self.agent,
                source: source.clone(),
                file: &file,
                byte_budget: self.policy.draft_bytes,
            };
            // The draft lives in this event alone. The row names the file.
            let mut shown = None;
            let change = Change { before, after };
            room.book
                .propose(ticket, now, Some(grant), change, |owner, view| {
                    let safe =
                        |text: &str| self.exclusions.receipt(text.into()).as_deref() == Some(text);
                    if safe(view.original) && safe(view.draft) {
                        shown = Some(Event::Offer {
                            id,
                            agent: owner.agent().into(),
                            path: path.into(),
                            original: view.original.into(),
                            draft: view.draft.into(),
                        });
                    }
                });
            let Some(event) = shown else {
                return Ok((None, held(id, "no_draft")));
            };
            let row = SavedContact {
                agent: self.agent.agent().into(),
                check_in: None,
                source: Some((source.id.clone(), source.revision)),
            };
            Ok((Some(Row::new(CONTACT, &row)), event))
        })
        .await
    }

    /// Present at most one thing. `cleared` carries the judge's answer for a
    /// check-in across a second look at the room.
    async fn step(&self, cleared: &mut Option<u64>) -> Result<Next, &'static str> {
        // An answer holds for this look only. A check-in postponed now is judged
        // again when it next fits.
        let approved = cleared.take();
        let now = Wall.now();
        let mut room = self.settled().await?;
        let quiet = self.policy.quiet_at(now);
        let due = room
            .promises
            .values()
            .filter(|p| !room.posted.contains(&p.promise) && p.due <= now.0)
            .min_by_key(|p| p.due)
            .cloned();
        if let Some(p) = due {
            let report = initiative::Report {
                owner: self.member(&p.agent)?,
                promise: p.promise.clone(),
                due: At(p.due),
                text: p.text.clone(),
            };
            if room.book.post_report(&report, now) {
                let row = Row::new(
                    REPORT,
                    &Posted {
                        promise: p.promise.clone(),
                    },
                );
                if self.log.append(room.latest, vec![row]).await?.is_none() {
                    return Ok(Next::Again);
                }
                return Ok(Next::Show(Box::new(Event::Report {
                    promise: p.promise,
                    agent: p.agent,
                    due_ms: p.due,
                    text: self.shown(&p.text),
                    notify: room.preference == ContactPreference::Open && !quiet,
                })));
            }
        }
        let later = room
            .promises
            .values()
            .filter(|p| !room.posted.contains(&p.promise) && p.due > now.0)
            .map(|p| p.due)
            .min();
        let sleep = |until: Option<u64>| {
            let at = until.into_iter().chain(later).min().unwrap_or(u64::MAX);
            Next::Sleep(at.saturating_sub(now.0).min(POLL_MS))
        };
        let Some((seq, waiting)) = room.waiting.pop_first() else {
            return Ok(sleep(None));
        };
        let expired = now.0.saturating_sub(waiting.since.0) >= self.policy.window_ms.get();
        let mut refusal = expired.then(|| "expired".to_owned());
        // The person may have excluded something since it was queued.
        if self.checked(&waiting.text).is_err() {
            refusal = Some("excluded".into());
        }
        if refusal.is_none() {
            // The host may have turned check-ins off since this one was queued.
            // Leave it to a process that allows them, or let it expire.
            if quiet || !self.policy.check_ins {
                return Ok(sleep(None));
            }
            match room.book.next(&self.agent) {
                Some(at) if at <= now => {}
                at => return Ok(sleep(at.map(|at| at.0))),
            }
            if approved != Some(seq) {
                refusal = self
                    .welcome(&format!("Check in with: {:?}", waiting.text))
                    .await
                    .err();
                if refusal.is_none() {
                    // Judging took time. The person may have closed the room.
                    *cleared = Some(seq);
                    return Ok(Next::Again);
                }
            }
        }
        if let Some(reason) = refusal {
            let row = Row::new(
                DROPPED,
                &Dropped {
                    check_in: seq,
                    reason,
                },
            );
            self.log.append(room.latest, vec![row]).await?;
            return Ok(Next::Again);
        }
        let Some(sender) = room.book.check_in(waiting.ticket, now) else {
            return Ok(sleep(None));
        };
        let row = SavedContact {
            agent: waiting.agent,
            check_in: Some(seq),
            source: None,
        };
        if self
            .log
            .append(room.latest, vec![Row::new(CONTACT, &row)])
            .await?
            .is_none()
        {
            return Ok(Next::Again);
        }
        Ok(Next::Show(Box::new(Event::CheckIn {
            agent: sender.agent().into(),
            text: waiting.text,
        })))
    }

    /// Runs beside an open conversation until the caller aborts it. A row
    /// commits before its event, so a crash can lose a notice, never repeat it.
    pub async fn run(self: Arc<Self>, events: SyncSender<Input>, cancel: Cancel) {
        let mut cleared = None;
        while !cancel.is_cancelled() {
            let wait = match self.step(&mut cleared).await {
                Ok(Next::Again) => continue,
                Ok(Next::Show(event)) => {
                    let mut input = Input::Live(event);
                    loop {
                        match events.try_send(input) {
                            Ok(()) => break,
                            Err(TrySendError::Disconnected(_)) => return,
                            Err(TrySendError::Full(back)) => input = back,
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    continue;
                }
                Ok(Next::Sleep(ms)) => ms,
                Err(cause) => {
                    eprintln!("psyche: cannot check the contact room ({cause})");
                    POLL_MS
                }
            };
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(wait.max(10))) => {}
            }
        }
    }
}

enum Next {
    Again,
    Show(Box<Event>),
    Sleep(u64),
}

fn held(id: u64, reason: &str) -> Event {
    Event::Held {
        id,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_cross_midnight_and_a_bad_policy_never_starts() {
        let policy = |quiet: &str| {
            Policy::parse(&format!(
                r#"{{"cap":1,"window_ms":1,"first_gap_ms":1,"utc_offset_min":60,"quiet":{quiet}}}"#
            ))
        };
        let night = policy(r#"["22:00","08:00"]"#).unwrap();
        let at = |hour: u64, minute: u64| At((hour * 60 + minute) * 60_000);
        // One hour east of UTC.
        for (time, quiet) in [
            (at(20, 59), false),
            (at(21, 0), true),
            (at(6, 59), true),
            (at(7, 0), false),
        ] {
            assert_eq!(night.quiet_at(time), quiet);
        }
        let noon = policy(r#"["12:00","13:00"]"#).unwrap();
        assert!(noon.quiet_at(at(11, 0)) && !noon.quiet_at(at(12, 0)));
        for bad in [
            r#"["22","08:00"]"#,
            r#"["24:00","08:00"]"#,
            r#"["08:00","08:00"]"#,
        ] {
            assert!(policy(bad).is_none());
        }
        for bad in ["{}", r#"{"cap":0,"window_ms":1,"first_gap_ms":1}"#] {
            assert!(Policy::parse(bad).is_none());
        }
    }
}
