// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One durable room per person, shared by every agent and process of a
//! product. The limits come from the host. Each contact is counted in the
//! commit seat before anyone sees it.
use super::log::{ATTEMPTS, BUSY, ENGINE, Log, Row, UNAVAILABLE, record};
use crate::{
    initiative::{self, Intent, Limits, Pending, Preference},
    live::{
        Wall,
        judgments::{self, Judge},
    },
    protocol::{ContactPreference, Event, ReportView},
    session::Input,
};
use psyche_behavior::advice::{Action, Change};
use psyche_kit::{exclusions::Exclusions, seat::CoreSeat};
use psyche_model::Clock;
use psyche_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
};
use psyche_record::Sessions;
use psyche_runtime::host::preview::ReadGrant;
use psyche_types::{At, Block, Cancel, Entry, Item, Note, Owner, Seen, SessionKey, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::{NonZeroU64, NonZeroUsize},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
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
/// Names the notes about what the agent still owes.
pub(super) const NOTE: &str = "pieria.commitments";
const OPEN: &str = "A commitment to the person that is still open. The report posts by itself when it is due, so keep to it and do not say that it was sent";
const NOTE_CHARS: usize = 4_000;
/// Another process can add work, so look again even without a local wake.
const POLL_MS: u64 = 15_000;
const TEXT_CHARS: usize = 4_000;
/// Look again this soon while an answer is still being written.
const BUSY_MS: u64 = 1_000;
/// How much of the conversation the judge reads.
const CONTEXT_LINES: usize = 12;
const CONTEXT_CHARS: usize = 400;

/// Who decides that a check-in fits this moment. Preferences, quiet hours and
/// limits always apply first.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Deciding {
    /// The dedicated judge or, without one, the background model. It sees the
    /// recent conversation and the time. No answer means no.
    #[default]
    Judge,
    /// The host has already decided when it asked for the check-in.
    Host,
}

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
    #[serde(default)]
    decision: Deciding,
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

    /// The person's local time, or UTC where nobody knows their zone.
    fn clock(&self, now: At) -> String {
        const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        let known = self
            .utc_offset_min
            .or_else(|| psyche_record::utc_offset_min(now));
        let offset = known.unwrap_or(0);
        let minutes = (now.0 / 60_000) as i64 + i64::from(offset);
        let (day, minute) = (minutes.div_euclid(1440), minutes.rem_euclid(1440));
        let weekday = DAYS[day.rem_euclid(7) as usize];
        let zone = match known {
            Some(_) => "in the person's time zone",
            None => "UTC, their time zone is unknown",
        };
        format!("{weekday} {:02}:{:02} ({zone})", minute / 60, minute % 60)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity: Option<String>,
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
    /// What the host saw the person doing when it asked.
    activity: Option<String>,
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
    /// The row behind each promise.
    accepted: BTreeMap<String, u64>,
    posted: BTreeSet<String>,
}

/// What the judge sees of this conversation, and the sources it came from.
struct Moment {
    /// The last recorded line, to notice that the conversation went on.
    through: u64,
    answering: bool,
    lines: Vec<String>,
    sources: Vec<SourceRef>,
    /// When the person last wrote.
    spoke: Option<At>,
}

pub(crate) struct Contacts {
    log: Log,
    agent: Owner,
    db: Sessions,
    key: SessionKey,
    policy: Policy,
    folder: PathBuf,
    may_read: bool,
    exclusions: Exclusions,
    judge: Arc<Judge>,
    /// Refusals the person has yet to see.
    dropped: Mutex<Vec<Event>>,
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
        seat: Arc<dyn CoreSeat>,
        (db, key): (Sessions, SessionKey),
        policy: Policy,
        (folder, may_read): (PathBuf, bool),
        exclusions: Exclusions,
        judge: Arc<Judge>,
    ) -> Self {
        let agent = key.owner.clone();
        let owner = Owner::new(agent.product(), agent.person(), "room").expect("fixed agent");
        Self {
            log: Log { seat, owner },
            agent,
            db,
            key,
            policy,
            folder,
            may_read,
            exclusions,
            judge,
            dropped: Mutex::default(),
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
            accepted: BTreeMap::new(),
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
                    let SavedText {
                        agent,
                        text,
                        activity,
                    } = read(text)?;
                    match room.book.queue(&self.member(&agent)?) {
                        Some(ticket) => {
                            let since = at;
                            let waiting = Waiting {
                                ticket,
                                text,
                                activity,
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
                    room.accepted.insert(promise.promise.clone(), row.seq);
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

    /// Wait until the room differs from the one read at `latest`. A change can
    /// be read before its own wake arrives, and that wake brings nothing new.
    async fn changed(&self, latest: u64) {
        loop {
            self.wake.notified().await;
            if self.log.latest().await != Ok(latest) {
                return;
            }
        }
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

    /// Promised reports of this agent that are not in the room yet, soonest
    /// first. Each names the message it stands beside, so the newest list wins.
    async fn owed(&self) -> Result<Vec<Note>, String> {
        let room = self.load().await?;
        let mut open: Vec<_> = room
            .promises
            .values()
            .filter(|p| p.agent == self.agent.agent() && !room.posted.contains(&p.promise))
            .collect();
        if open.is_empty() {
            return Ok(vec![]);
        }
        open.sort_by_key(|p| p.due);
        let number = super::message_number(&self.db, &self.key)?;
        let now = Wall.now();
        let mut left = NOTE_CHARS;
        let mut notes = vec![];
        for promise in open {
            let report: String = self
                .shown(&promise.text)
                .chars()
                .take(CONTEXT_CHARS)
                .collect();
            let text = format!(
                "{OPEN} (message: {number}, due: {}, {} minutes from now): {report}",
                self.policy.clock(At(promise.due)),
                promise.due.saturating_sub(now.0) / 60_000
            );
            let Some(rest) = left.checked_sub(text.chars().count()) else {
                eprintln!("psyche: too many commitments are open. The latest were left out");
                break;
            };
            left = rest;
            notes.push(Note {
                text,
                from: vec![record(room.accepted[&promise.promise])],
                seen: Seen::ModelOnly,
            });
        }
        Ok(notes)
    }

    /// Whether anything may be said unprompted at this hour.
    pub async fn welcomes(&self) -> Result<bool, &'static str> {
        let open = self.load().await?.preference == ContactPreference::Open;
        Ok(open && !self.policy.quiet_at(Wall.now()))
    }

    pub async fn prefer(&self, value: ContactPreference) -> Result<(), &'static str> {
        self.change(value, |_| true).await.map(drop)
    }

    /// `allowed` sees the preference that this change would replace, also when
    /// another session has just written it. Returns its answer.
    async fn change(
        &self,
        value: ContactPreference,
        allowed: impl Fn(ContactPreference) -> bool,
    ) -> Result<bool, &'static str> {
        let (allowed, cancelled) = self
            .commit(|room| {
                if !allowed(room.preference) {
                    return Ok((None, (false, vec![])));
                }
                if room.preference == value {
                    return Ok((None, (true, vec![])));
                }
                let gone = match value {
                    ContactPreference::Open => vec![],
                    _ => std::mem::take(&mut room.waiting).into_values().collect(),
                };
                let row = Row::new(PREFERENCE, &SavedPreference { preference: value });
                Ok((Some(row), (true, gone)))
            })
            .await?;
        for waiting in cancelled {
            self.refuse(waiting.agent, "contact_closed", &waiting.text);
        }
        self.wake.notify_one();
        self.settled().await?;
        Ok(allowed)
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
            Intent::Quiet => {
                // Asking for quiet never loosens an earlier request to stop.
                self.change(ContactPreference::Quiet, |old| {
                    old != ContactPreference::Stopped
                })
                .await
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

    pub async fn check_in(
        &self,
        id: u64,
        text: &str,
        activity: Option<&str>,
    ) -> Result<Event, &'static str> {
        if !self.policy.check_ins {
            return Ok(held(id, "check_ins_off"));
        }
        let saved = SavedText {
            agent: self.agent.agent().into(),
            text: self.checked(text)?,
            activity: activity.map(|a| self.checked(a)).transpose()?,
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

    /// Record why something will not be said, for the log and the screen.
    fn refuse(&self, agent: String, reason: &str, text: &str) {
        eprintln!("psyche: a check-in from {agent} was dropped ({reason})");
        let event = Event::CheckInDropped {
            agent,
            reason: reason.into(),
            text: self.checked(text).ok(),
        };
        let mut dropped = self.dropped.lock().unwrap_or_else(PoisonError::into_inner);
        dropped.push(event);
    }

    /// A withdrawn line keeps its place in the history without its words. Leave
    /// it out, because citing it voids every answer. Exclusions apply again.
    fn moment(&self) -> Result<Moment, &'static str> {
        const UNREADABLE: &str = "Cannot read this conversation.";
        let items = self.db.history(&self.key).map_err(|_| UNREADABLE)?;
        let entries = self.db.entries(&self.key).map_err(|_| UNREADABLE)?;
        let words = |item: &&Item| matches!(item.event, Entry::Words(_));
        let last = items.iter().rfind(words);
        let answering = last.is_some_and(|last| {
            !entries
                .items
                .iter()
                .any(|i| i.run == last.run && matches!(i.event, Entry::Ended { .. }))
        });
        let mut lines = vec![];
        let mut sources = vec![];
        let standing = |item: &&Item| !entries.withdrawn.contains(&item.seq);
        for item in items.iter().rev().filter(standing) {
            let (who, text) = match &item.event {
                Entry::Words(message) => ("person", message.text.clone()),
                Entry::Answer { answer, .. } => {
                    let text = answer.blocks.iter().filter_map(|block| match block {
                        Block::Text(text) => Some(text.as_str()),
                        _ => None,
                    });
                    ("agent", text.collect())
                }
                _ => continue,
            };
            let Some(text) = self
                .exclusions
                .receipt(text)
                .filter(|t| !t.trim().is_empty())
            else {
                continue;
            };
            let short: String = text.chars().take(CONTEXT_CHARS).collect();
            lines.push(format!("{who}: {short:?}"));
            sources.push(psyche_kit::evidence::source(
                &self.key,
                item,
                &entries.origins,
            ));
            if lines.len() == CONTEXT_LINES {
                break;
            }
        }
        lines.reverse();
        Ok(Moment {
            through: items.last().map_or(0, |item| item.seq),
            answering,
            lines,
            sources,
            spoke: last.map(|item| item.at),
        })
    }

    /// Ask whether speaking up fits now, given the conversation and the time.
    /// Silence, doubt and an outage all mean no.
    async fn welcome(&self, wish: &str, moment: &Moment, cancel: &Cancel) -> Result<(), String> {
        if self.policy.decision == Deciding::Host {
            return Ok(());
        }
        let now = Wall.now();
        let spoke = moment.spoke.map_or("never in this session".into(), |at| {
            format!("{} minutes ago", now.0.saturating_sub(at.0) / 60_000)
        });
        let lines = if moment.lines.is_empty() {
            "(none yet)".into()
        } else {
            moment.lines.join("\n")
        };
        let evidence = format!(
            "The person is not waiting for a reply. The agent would speak first. The agent can \
             send it now, even if it said earlier that it could not.\n\
             Local time: {}\nThe person last wrote: {spoke}\nRecent conversation:\n{lines}\n{wish}",
            self.policy.clock(now)
        );
        let judged = judgments::contact(
            &self.judge,
            &self.key.name,
            &evidence,
            moment.sources.clone(),
            cancel,
        )
        .await;
        match judged {
            Some(decision) if decision.action == Action::Reply => Ok(()),
            Some(decision) => Err(format!("{:?}", decision.reason).to_lowercase()),
            None => Err("judgment_unavailable".into()),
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
        let moment = self.moment()?;
        if let Err(reason) = self.welcome(&evidence, &moment, &Cancel::default()).await {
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
    /// check-in across a second look at the room, for the same conversation.
    async fn step(&self, cleared: &mut Option<(u64, u64)>) -> Result<Next, &'static str> {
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
        let kept = |text: &String| self.checked(text).is_ok();
        if !kept(&waiting.text) || !waiting.activity.as_ref().is_none_or(kept) {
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
            // Never speak over an answer. Its end may also change the verdict.
            let moment = self.moment()?;
            if moment.answering {
                return Ok(Next::Sleep(BUSY_MS));
            }
            if approved != Some((seq, moment.through)) {
                let seen = waiting.activity.as_ref().map(|activity| {
                    let minutes = now.0.saturating_sub(waiting.since.0) / 60_000;
                    format!("What the person was doing {minutes} minutes ago: {activity:?}\n")
                });
                let wish = format!(
                    "{}Check in with: {:?}",
                    seen.unwrap_or_default(),
                    waiting.text
                );
                let cancel = Cancel::default();
                let mut judging = Box::pin(self.welcome(&wish, &moment, &cancel));
                let due = later.map_or(u64::MAX, |at| at.saturating_sub(now.0));
                let judged = tokio::select! {
                    biased;
                    judged = &mut judging => Some(judged),
                    // A promised report or a change to the room goes first.
                    () = self.changed(room.latest) => None,
                    () = tokio::time::sleep(Duration::from_millis(due)) => None,
                };
                let Some(judged) = judged else {
                    cancel.cancel();
                    let _ = judging.await;
                    return Ok(Next::Again);
                };
                refusal = judged.err();
                if refusal.is_none() {
                    // Judging took time. The person may have closed the room.
                    *cleared = Some((seq, moment.through));
                    return Ok(Next::Again);
                }
                // What was judged is no longer the conversation they are in.
                if self.moment()?.through != moment.through {
                    return Ok(Next::Again);
                }
            }
        }
        if let Some(reason) = refusal {
            let row = Row::new(
                DROPPED,
                &Dropped {
                    check_in: seq,
                    reason: reason.clone(),
                },
            );
            if self.log.append(room.latest, vec![row]).await?.is_some() {
                self.refuse(waiting.agent, &reason, &waiting.text);
            }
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
            let next = self.step(&mut cleared).await;
            let dropped = {
                let mut dropped = self.dropped.lock().unwrap_or_else(PoisonError::into_inner);
                std::mem::take(&mut *dropped)
            };
            for event in dropped {
                if !show(&events, Box::new(event)).await {
                    return;
                }
            }
            let wait = match next {
                Ok(Next::Again) => continue,
                Ok(Next::Show(event)) => {
                    if !show(&events, event).await {
                        return;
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

/// What this agent still owes the person, beside each of their messages. A
/// delegated worker hears nothing about it.
pub(crate) struct Commitments(pub Arc<Contacts>);

impl Plug<Heard> for Commitments {
    fn name(&self) -> &str {
        NOTE
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if input.owner != self.0.key.owner || input.session != self.0.key.name {
                return Ok(vec![]);
            }
            self.0.owed().await.map_err(PlugError)
        })
    }
}

/// Returns false once nobody reads the events.
pub(crate) async fn show(events: &SyncSender<Input>, event: Box<Event>) -> bool {
    hand(events, Input::Live(event)).await
}

pub(crate) async fn hand(events: &SyncSender<Input>, mut input: Input) -> bool {
    loop {
        match events.try_send(input) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => input = back,
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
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
    fn the_judge_reads_the_local_day_and_time() {
        let policy = |zone: &str| {
            Policy::parse(&format!(
                r#"{{"cap":1,"window_ms":1,"first_gap_ms":1,"utc_offset_min":{zone}}}"#
            ))
            .unwrap()
        };
        // Tuesday 2026-12-29 at 17:18 UTC.
        let now = At(1_798_564_680_000 + 60 * 60_000);
        assert!(
            policy("0").clock(now).starts_with("Tue 18:18"),
            "{}",
            policy("0").clock(now)
        );
        assert!(policy("540").clock(now).starts_with("Wed 03:18"));
        assert!(policy("-60").clock(At(0)).starts_with("Wed 23:00"));
    }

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
