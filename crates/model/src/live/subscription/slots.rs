// SPDX-License-Identifier: AGPL-3.0-only
//! Which sign-in answers a request. Every subscription connection uses this,
//! whether it drives a client or speaks HTTP. It knows no provider.
//!
//! A conversation keeps its sign-in while that one is open. A new one goes to
//! the pinned sign-in, then the chosen order, then the most room left. Only a
//! limit for which the provider refused closes a sign-in, until it resets. A
//! reading of what is used chooses between sign-ins and closes none, unless the
//! owner set a [`Cutoff`]. A failed sign-in has no reset: it is tried last until
//! it answers again.
use super::{Cutoff, SignIn, Subscription, clock, exhausted, fatal};
use crate::live::failure::malformed;
use psys_outlets::BoxFuture;
use psys_types::{BudgetStop, ModelError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const HOUR: u64 = 60 * 60 * 1000;
/// The form of the file that [`Known`] describes.
const REVISION: u8 = 2;
/// The shortest subscription window, for a limit without a reset time.
const WINDOW: u64 = 5 * HOUR;
/// No window is longer than a month, so a later reset was misread.
const LONGEST: u64 = 35 * 24 * HOUR;
/// Sign-ins this close in room count as equal.
const SIMILAR: f64 = 0.10;
/// Room that a weekly reset is about to renew is spent first.
const SOON: u64 = 24 * HOUR;
/// How long a reading of the remaining room stays good enough to choose by.
const FRESH: u64 = 5 * 60 * 1000;

/// One allowance of a sign-in, as its provider last reported it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(in crate::live) struct Window {
    /// Part of the model names it covers. `None` covers every model.
    pub family: Option<String>,
    /// The used fraction, from 0 to 1.
    pub used: f64,
    /// Milliseconds since 1970.
    pub reset_at: Option<u64>,
    pub weekly: bool,
}

/// A reported reset time in milliseconds, whichever unit it arrived in. A past
/// one stays, since it says that the window is over. `None` if no unit makes
/// sense of it: believing it would close the account for good.
fn believable(at: u64, now: u64) -> Option<u64> {
    let latest = now.saturating_add(LONGEST);
    [at, at / 1000, at.saturating_mul(1000)]
        .into_iter()
        .find(|at| (now + 1..=latest).contains(at))
        .or((at <= now).then_some(at))
}

impl Window {
    /// `None` if the used share is no number, because that says nothing.
    fn checked(mut self) -> Option<Self> {
        self.used.is_finite().then(|| {
            self.used = self.used.clamp(0.0, 1.0);
            self
        })
    }
}

/// Windows from a file. One that cannot be read must not cost the others or the
/// limits beside it. Earlier versions wrote a share that is no number as null.
fn readable<'de, D: serde::Deserializer<'de>>(
    file: D,
) -> Result<BTreeMap<String, Window>, D::Error> {
    let windows = BTreeMap::<String, serde_json::Value>::deserialize(file)?;
    let read = |window| serde_json::from_value::<Window>(window).ok()?.checked();
    Ok(windows
        .into_iter()
        .filter_map(|(name, window)| Some((name, read(window)?)))
        .collect())
}

/// What a connection learned about a sign-in, before or after a request.
#[cfg_attr(test, derive(Clone, Debug))]
pub(in crate::live) enum Report {
    /// The room left in one window. It closes the sign-in only at a [`Cutoff`].
    Headroom {
        name: String,
        window: Window,
        /// Whether the provider would continue past the limit for money.
        payable: bool,
    },
    /// The provider refused for a limit.
    RateLimit {
        family: Option<String>,
        reset_at: Option<u64>,
    },
    /// The sign-in is missing, expired or revoked. Waiting does not help.
    AuthError,
}

/// Why a sign-in stopped before finishing its answer.
#[derive(Debug, PartialEq)]
pub(in crate::live) enum Halt {
    /// Follows a [`Report::RateLimit`].
    Exhausted,
    /// Follows a [`Report::AuthError`].
    SignedOut,
    /// A resident conversation no longer matches the journal. No answer was
    /// released, so the recorded conversation can start a new one.
    Stale,
    Model(ModelError),
}

impl From<ModelError> for Halt {
    fn from(error: ModelError) -> Self {
        Self::Model(error)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    /// Reset times by model family. An empty family covers every model.
    limits: BTreeMap<String, u64>,
    #[serde(deserialize_with = "readable")]
    windows: BTreeMap<String, Window>,
    /// The windows past whose end the account pays. A [`Cutoff`] closes these
    /// when somebody asks, so a new setting counts at once.
    payable: BTreeSet<String>,
    /// Below 2 in a file whose limits can come from a reading or from paid
    /// extra usage instead of a refusal.
    revision: u8,
    read_at: u64,
    signed_out: bool,
    /// When the provider last refused the sign-in. Zero in an earlier file.
    signed_out_at: u64,
    /// A digest of the account this describes, if the connection can tell.
    owner: Option<String>,
    /// The file does not hold this yet, because it could not be written.
    #[serde(skip)]
    unsaved: bool,
}

fn covers(family: &str, model: &str) -> bool {
    model.contains(family)
}

impl Known {
    /// Every closed model family and when it opens again.
    fn closed(&self, now: u64, cutoff: Option<Cutoff>) -> BTreeMap<String, u64> {
        let mut closed = self.limits.clone();
        for name in &self.payable {
            if let Some(cutoff) = cutoff
                && let Some(window) = self.windows.get(name)
                && window.used >= cutoff.fraction()
            {
                let at = window.reset_at.unwrap_or(self.read_at + WINDOW);
                let family = window.family.clone().unwrap_or_default();
                let until = closed.entry(family).or_default();
                *until = at.max(*until);
            }
        }
        closed.retain(|_, until| *until > now);
        closed
    }

    fn limited(&self, model: &str, now: u64, cutoff: Option<Cutoff>) -> Option<u64> {
        let closed = self.closed(now, cutoff).into_iter();
        closed
            .filter(|(family, _)| covers(family, model))
            .map(|(_, until)| until)
            .max()
    }

    /// Earlier versions recorded a full window and the use of paid extra usage
    /// as if the provider had refused. Nothing tells those from a refusal, and
    /// a real limit is recorded again at the first one.
    fn upgrade(&mut self) {
        if self.revision < REVISION {
            self.limits.clear();
            self.revision = REVISION;
        }
    }

    /// Replace times that nobody should have believed, from an earlier version
    /// or a clock that ran ahead. The shortest window since the file was written
    /// stands in for them, so that a closed account does not open at once.
    /// Counting from now instead would move that time with every look.
    fn heal(&mut self, now: u64, written: Option<u64>) {
        if self.read_at > now.saturating_add(FRESH) {
            self.read_at = 0;
        }
        let written = written.filter(|at| *at <= now.saturating_add(FRESH));
        let instead = written.unwrap_or(self.read_at) + WINDOW;
        let resets = self
            .windows
            .values_mut()
            .filter_map(|w| w.reset_at.as_mut());
        for at in self.limits.values_mut().chain(resets) {
            *at = believable(*at, now).unwrap_or(instead);
        }
    }

    /// The windows that a request to this model draws from and still count.
    fn windows(&self, model: &str, now: u64) -> impl Iterator<Item = &Window> {
        self.windows.values().filter(move |window| {
            window.reset_at.is_none_or(|at| at > now)
                && covers(window.family.as_deref().unwrap_or_default(), model)
        })
    }

    /// An unread sign-in counts as unused, so trying it yields a reading.
    fn room(&self, model: &str, now: u64) -> f64 {
        let used = self.windows(model, now).map(|window| window.used);
        1.0 - used.fold(0.0, f64::max)
    }

    fn renews(&self, model: &str, now: u64) -> u64 {
        self.windows(model, now)
            .filter(|window| window.weekly)
            .filter_map(|window| window.reset_at)
            .filter(|at| *at <= now + SOON)
            .min()
            .unwrap_or(u64::MAX)
    }
}

/// One configured sign-in and what is known about it.
pub(in crate::live) struct Slot {
    pub account: String,
    pub directory: Option<PathBuf>,
    /// Whether this process has already checked who is signed in.
    pub checked: AtomicBool,
    file: Option<PathBuf>,
    known: Mutex<Known>,
    cutoff: Option<Cutoff>,
    seats: Mutex<Seats>,
}

/// How many requests use a sign-in right now. Only a hub sets a limit.
#[derive(Default)]
struct Seats {
    taken: usize,
    most: Option<usize>,
}

/// One request's place on a sign-in until its answer ends.
pub(in crate::live) struct Seat(Arc<Slot>);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.seats().taken -= 1;
    }
}

fn load(file: &Path) -> Option<Known> {
    let mut known: Known = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    known.upgrade();
    Some(known)
}

/// When the file last changed, in milliseconds since 1970.
fn written(file: &Path) -> Option<u64> {
    let changed = std::fs::metadata(file).ok()?.modified().ok()?;
    let since = changed.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(since.as_millis()).ok()
}

fn save(file: &Path, known: &Known) -> std::io::Result<()> {
    let folder = file.parent().ok_or(ErrorKind::InvalidInput)?;
    let mut next = tempfile::NamedTempFile::new_in(folder)?;
    next.write_all(&serde_json::to_vec(known)?)?;
    next.persist(file)?;
    Ok(())
}

/// Hold other processes back while one changes the file.
fn hold(file: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(file.parent().ok_or(ErrorKind::InvalidInput)?)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

impl Slot {
    pub fn new(settings: &Subscription, sign_in: &SignIn) -> Self {
        let directory = sign_in.directory.clone();
        let mut name = Sha256::new();
        name.update(settings.provider.name());
        name.update([0]);
        if let Some(path) = &directory {
            name.update(path.as_os_str().as_encoded_bytes());
        }
        let name = base16ct::lower::encode_string(&name.finalize());
        let state = settings.state.as_ref();
        Self {
            account: sign_in.account.clone(),
            directory,
            checked: AtomicBool::new(false),
            file: state.map(|folder| folder.join(format!("{name}.json"))),
            known: Mutex::default(),
            cutoff: settings.cutoff,
            seats: Mutex::default(),
        }
    }

    fn seats(&self) -> MutexGuard<'_, Seats> {
        self.seats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Let at most this many requests use the sign-in at the same time.
    pub fn limit(&self, most: usize) {
        self.seats().most = Some(most);
    }

    fn full(&self) -> bool {
        let seats = self.seats();
        seats.most.is_some_and(|most| seats.taken >= most)
    }

    /// `None` while every place is taken.
    pub fn seat(self: &Arc<Self>) -> Option<Seat> {
        let mut seats = self.seats();
        if seats.most.is_some_and(|most| seats.taken >= most) {
            return None;
        }
        seats.taken += 1;
        drop(seats);
        Some(Seat(self.clone()))
    }

    /// Everything known here or recorded by another process. A limit only
    /// ends by its own reset, so the later one always counts.
    fn known(&self) -> MutexGuard<'_, Known> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut read) = self.file.as_deref().and_then(load) {
            if read.owner == known.owner {
                for (family, until) in &known.limits {
                    let limit = read.limits.entry(family.clone()).or_default();
                    *limit = (*limit).max(*until);
                }
                if known.unsaved && known.read_at >= read.read_at {
                    read.windows = std::mem::take(&mut known.windows);
                    read.payable = std::mem::take(&mut known.payable);
                    read.read_at = known.read_at;
                    read.unsaved = true;
                }
            }
            *known = read;
        }
        known.heal(clock::now(), self.file.as_deref().and_then(written));
        known
    }

    fn change(&self, change: impl FnOnce(&mut Known)) {
        let lock = self.file.as_deref().map(hold);
        let mut known = self.known();
        change(&mut known);
        known.revision = REVISION;
        // Without the file, what memory holds still counts in this process.
        if let (Some(file), Some(lock)) = (&self.file, lock) {
            known.unsaved = lock.and_then(|_lock| save(file, &known)).is_err();
        }
    }

    /// When a limit that covers this model resets, if one is reached.
    pub fn limited(&self, model: &str) -> Option<u64> {
        self.known().limited(model, clock::now(), self.cutoff)
    }

    /// When the fullest known window resets, for a limit reported without a time.
    pub fn renewal(&self) -> Option<u64> {
        let (known, now) = (self.known(), clock::now());
        let windows = known.windows.values();
        windows
            .filter(|window| window.reset_at.is_some_and(|at| at > now))
            .max_by(|a, b| a.used.total_cmp(&b.used))
            .and_then(|window| window.reset_at)
    }

    /// The full window that this model draws from, as model family and reset.
    pub fn spent(&self, model: &str) -> Option<(Option<String>, Option<u64>)> {
        let known = self.known();
        known
            .windows(model, clock::now())
            .filter(|window| window.used >= 1.0)
            .map(|window| (window.family.clone(), window.reset_at))
            // One that covers every model comes before one of this model.
            .max_by_key(|(family, reset_at)| (family.is_none(), *reset_at))
    }

    /// The provider refused this model for a limit without naming it. A full
    /// window tells which one. Otherwise it may cover every model.
    pub fn refused(&self, model: &str) {
        let (family, reset_at) = self.spent(model).unwrap_or_default();
        self.report(Report::RateLimit { family, reset_at });
    }

    /// Whether the owner wants this account left at a [`Cutoff`]. Only then is
    /// its use read before a request.
    pub const fn guarded(&self) -> bool {
        self.cutoff.is_some()
    }

    /// Name the account now signed in here. What was known about another one
    /// says nothing about its limits.
    pub fn belongs_to(&self, owner: &str) {
        let is = |known: &Known| known.owner.as_deref() == Some(owner);
        if !is(&self.known()) {
            self.change(|known| {
                if !is(known) {
                    *known = Known {
                        owner: Some(owner.into()),
                        ..Known::default()
                    };
                }
            });
        }
    }

    /// Whether a recent reading still describes the room this account has.
    pub fn fresh(&self, owner: &str) -> bool {
        let (known, now) = (self.known(), clock::now());
        let read = known.read_at;
        known.owner.as_deref() == Some(owner)
            && now.saturating_sub(read) <= FRESH
            && known
                .windows
                .values()
                .filter_map(|window| window.reset_at)
                .all(|at| at > now || at <= read)
    }

    pub fn report(&self, report: Report) {
        self.record(None, report);
    }

    /// Report on one account. A late report about an account that is no
    /// longer signed in here is ignored.
    pub fn report_for(&self, owner: &str, report: Report) {
        self.record(Some(owner), report);
    }

    fn record(&self, owner: Option<&str>, report: Report) {
        let now = clock::now();
        let current = |known: &Known| owner.is_none() || known.owner.as_deref() == owner;
        let limit = |family: Option<String>, reset_at: Option<u64>| {
            let until = reset_at.and_then(|at| believable(at, now));
            let until = until.filter(|at| *at > now).unwrap_or(now + WINDOW);
            self.change(|known| {
                if !current(known) {
                    return;
                }
                known.limits.retain(|_, until| *until > now);
                // Two windows can close the same models. Both must reset.
                let limit = known.limits.entry(family.unwrap_or_default()).or_default();
                *limit = until.max(*limit);
            });
        };
        match report {
            Report::Headroom {
                name,
                window,
                payable,
            } => {
                let Some(mut window) = window.checked() else {
                    return;
                };
                window.reset_at = window.reset_at.and_then(|at| believable(at, now));
                self.change(|known| {
                    if current(known) {
                        if payable {
                            known.payable.insert(name.clone());
                        } else {
                            known.payable.remove(&name);
                        }
                        known.windows.insert(name, window);
                        known.read_at = now;
                    }
                });
            }
            Report::RateLimit { family, reset_at } => limit(family, reset_at),
            Report::AuthError => {
                self.checked.store(false, Ordering::Relaxed);
                self.change(|known| {
                    if current(known) {
                        known.signed_out = true;
                        known.signed_out_at = now;
                    }
                });
            }
        }
    }

    /// The sign-in works again.
    pub fn renewed(&self) {
        if self.known().signed_out {
            self.change(|known| known.signed_out = false);
        }
    }

    /// The person signed out. Nothing known about the old account counts for
    /// the next one. An account that stays configured is tried last until then.
    pub fn left(&self, stays: bool) {
        if stays {
            self.change(|known| {
                *known = Known {
                    signed_out: true,
                    signed_out_at: clock::now(),
                    ..Known::default()
                };
            });
        } else if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }

    pub fn standing(&self) -> Standing {
        let (known, now) = (self.known().clone(), clock::now());
        let current = |window: &&Window| window.reset_at.is_none_or(|at| at > now);
        Standing {
            account: self.account.clone(),
            needs_sign_in: known.signed_out,
            refused_at: known.signed_out.then_some(known.signed_out_at),
            used: known
                .windows
                .values()
                .filter(current)
                .map(|window| window.used)
                .reduce(f64::max),
            limits: known.closed(now, self.cutoff).into_iter().collect(),
        }
    }
}

/// What is known about one sign-in, for a person to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub account: String,
    /// The provider refused this sign-in. It has no reset time.
    pub needs_sign_in: bool,
    /// When that was, in milliseconds since 1970. An official client can sign in
    /// again without telling anyone here, so this grows old. `None` without a
    /// refusal.
    pub refused_at: Option<u64>,
    /// The used fraction of its fullest allowance, if one was reported.
    pub used: Option<f64>,
    /// Reached limits as model family and reset time in milliseconds since
    /// 1970. An empty family covers every model.
    pub limits: Vec<(String, u64)>,
}

/// One request that can go to any sign-in of its provider.
pub(in crate::live) trait Ask: Sync {
    type Answer: Send;
    /// Report the room left without sending a model request. The default
    /// leaves a sign-in unread, so configured order decides.
    fn measure<'a>(&'a self, _slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// Reach the first piece of an answer. Report a limit or a failed sign-in
    /// to the slot before returning [`Halt::Exhausted`] or [`Halt::SignedOut`].
    fn ask<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, Result<Self::Answer, Halt>>;
}

/// The sign-ins of one provider, as one session uses them.
pub(in crate::live) struct Slots {
    /// Pinned first, then in the chosen order, then as configured.
    slots: Vec<Arc<Slot>>,
    /// How many of them have a place chosen by the person.
    ranked: usize,
    /// The sign-in that answered each model last, newest at the end.
    assigned: Mutex<Vec<(String, usize)>>,
}

impl Slots {
    pub fn open(settings: &Subscription) -> Result<Self, ModelError> {
        let invalid = || fatal("Invalid model configuration");
        let accounts: Vec<_> = settings.sign_ins.iter().map(|s| &s.account).collect();
        let usable = |s: &SignIn| {
            !s.account.trim().is_empty()
                && !s.account.contains(char::is_control)
                && s.directory.as_ref().is_none_or(|dir| dir.is_absolute())
        };
        if accounts.is_empty() || !settings.sign_ins.iter().all(usable) {
            return Err(invalid());
        }
        let mut order: Vec<usize> = Vec::new();
        for chosen in settings.pin.iter().chain(&settings.order) {
            let found = accounts.iter().position(|name| *name == chosen);
            let found = found.ok_or_else(invalid)?;
            if !order.contains(&found) {
                order.push(found);
            }
        }
        let ranked = order.len();
        let rest: Vec<_> = (0..accounts.len()).filter(|i| !order.contains(i)).collect();
        order.extend(rest);
        let slot = |i: &usize| Arc::new(Slot::new(settings, &settings.sign_ins[*i]));
        Ok(Self {
            slots: order.iter().map(slot).collect(),
            ranked,
            assigned: Mutex::default(),
        })
    }

    /// The same sign-ins, narrowed to these accounts, for another
    /// conversation. It shares what is known about each of them, but not which
    /// one answered last. `None` if no account is left.
    pub fn lend(&self, accounts: &[String]) -> Option<Self> {
        let kept = |slot: &&Arc<Slot>| accounts.contains(&slot.account);
        let slots: Vec<_> = self.slots.iter().filter(kept).cloned().collect();
        (!slots.is_empty()).then(|| Self {
            ranked: self.slots[..self.ranked].iter().filter(kept).count(),
            slots,
            assigned: Mutex::default(),
        })
    }

    pub fn find(&self, account: &str) -> Option<&Slot> {
        let mut slots = self.slots.iter();
        slots
            .find(|slot| slot.account == account)
            .map(|slot| &**slot)
    }

    fn assigned(&self) -> MutexGuard<'_, Vec<(String, usize)>> {
        self.assigned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn assign(&self, model: &str, slot: usize) {
        let mut assigned = self.assigned();
        assigned.retain(|(known, _)| known != model);
        assigned.push((model.to_owned(), slot));
    }

    /// The journal says who answered last before this process started.
    pub fn remember(&self, model: &str, account: &str) {
        if self.assigned().iter().all(|(known, _)| known != model)
            && let Some(slot) = self.slots.iter().position(|s| s.account == account)
        {
            self.assign(model, slot);
        }
    }

    /// The same model's sign-in, or the one this session used last.
    fn preferred(&self, model: &str) -> Option<usize> {
        let assigned = self.assigned();
        let own = assigned.iter().find(|(known, _)| known == model);
        own.or(assigned.last()).map(|(_, slot)| *slot)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<Slot>> {
        self.slots.iter()
    }

    /// The sign-in that will probably answer this model next.
    pub fn likely(&self, model: &str) -> Option<&Arc<Slot>> {
        self.slots.get(self.preferred(model).unwrap_or_default())
    }

    async fn choose<A: Ask>(&self, model: &str, tried: &[usize], request: &A) -> Option<usize> {
        let now = clock::now();
        let open = || {
            let slots = self.slots.iter().enumerate();
            let mut ready: Vec<_> = slots
                .filter(|(i, _)| !tried.contains(i))
                .filter(|(_, slot)| slot.limited(model).is_none())
                .map(|(i, slot)| (i, slot.known().clone()))
                .collect();
            if ready.iter().any(|(_, known)| !known.signed_out) {
                ready.retain(|(_, known)| !known.signed_out);
            }
            ready
        };
        let vacant = |ready: &mut Vec<(usize, Known)>| {
            if ready.iter().any(|(i, _)| !self.slots[*i].full()) {
                ready.retain(|(i, _)| !self.slots[*i].full());
            }
        };
        let mut ready = open();
        if ready.iter().all(|(_, known)| known.signed_out) {
            return ready.first().map(|(i, _)| *i);
        }
        let preferred = self.preferred(model);
        // Only a conversation without a sign-in of its own avoids a full one.
        if preferred.is_none() {
            vacant(&mut ready);
        }
        let settled = |i: usize| Some(i) == preferred || (preferred.is_none() && i < self.ranked);
        // A session whose own sign-in closed also follows the person's order.
        let first = ready.iter().map(|(i, _)| *i);
        if let Some(i) = first
            .clone()
            .find(|i| settled(*i))
            .or_else(|| first.clone().find(|i| *i < self.ranked))
        {
            return Some(i);
        }
        if ready.len() > 1 {
            let unread = ready
                .iter()
                .filter(|(_, known)| now.saturating_sub(known.read_at) > FRESH);
            let reads = unread.map(|(i, _)| request.measure(&self.slots[*i]));
            all(reads.collect()).await;
            // A reading can also show a failed sign-in or reach a cutoff.
            ready = open();
            vacant(&mut ready);
        }
        let room = |known: &Known| known.room(model, now);
        let most = ready.iter().map(|(_, k)| room(k)).fold(0.0, f64::max);
        ready
            .iter()
            .filter(|(_, known)| room(known) >= most - SIMILAR)
            .min_by_key(|(i, known)| (known.renews(model, now), *i))
            .map(|(i, _)| *i)
    }

    /// Reach the first piece of an answer. Only a sign-in that released
    /// nothing is replaced, so no request is ever answered twice.
    ///
    /// `failed` already stopped for this request. `account` always names the
    /// sign-in that was asked last. Keep the seat until the answer ends. A
    /// request that finds no seat has not been sent.
    pub async fn serve<A: Ask>(
        &self,
        model: &str,
        failed: Option<&Arc<Slot>>,
        account: &mut Option<String>,
        request: &A,
    ) -> Result<(A::Answer, Seat), ModelError> {
        let failed = failed.and_then(|f| self.slots.iter().position(|s| Arc::ptr_eq(s, f)));
        let mut tried: Vec<_> = failed.into_iter().collect();
        while let Some(i) = self.choose(model, &tried, request).await {
            let slot = &self.slots[i];
            *account = Some(slot.account.clone());
            let Some(seat) = slot.seat() else {
                return Err(ModelError::BudgetDeferred(BudgetStop::Busy));
            };
            match request.ask(slot).await {
                Ok(answer) => {
                    slot.renewed();
                    self.assign(model, i);
                    return Ok((answer, seat));
                }
                Err(Halt::Model(error)) => {
                    // A passing failure is no reason to try another account.
                    if self.preferred(model).is_none() {
                        self.assign(model, i);
                    }
                    return Err(error);
                }
                Err(Halt::Stale) => return Err(malformed()),
                Err(Halt::Exhausted | Halt::SignedOut) => tried.push(i),
            }
        }
        Err(self.stopped(model))
    }

    /// Settle a sign-in that failed after part of its answer was released.
    /// The runtime decides whether to ask again, and a new attempt starts on
    /// the next sign-in.
    pub fn interrupted(&self, halt: Halt, model: &str) -> ModelError {
        match halt {
            Halt::Model(error) => error,
            Halt::Stale => malformed(),
            Halt::Exhausted | Halt::SignedOut
                if self.slots.iter().all(|s| s.limited(model).is_some()) =>
            {
                self.stopped(model)
            }
            Halt::Exhausted | Halt::SignedOut => ModelError::Later { after_ms: Some(0) },
        }
    }

    fn stopped(&self, model: &str) -> ModelError {
        let resets = self.slots.iter().filter_map(|slot| slot.limited(model));
        let reached = resets.clone().count();
        match resets.min() {
            Some(first) => exhausted(first, reached == self.slots.len()),
            None => fatal(super::SIGN_IN),
        }
    }
}

/// Wait for every reading at once.
async fn all(mut reads: Vec<BoxFuture<'_, ()>>) {
    std::future::poll_fn(|context| {
        reads.retain_mut(|read| read.as_mut().poll(context).is_pending());
        if reads.is_empty() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;
