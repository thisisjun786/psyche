// SPDX-License-Identifier: AGPL-3.0-only
//! When to wake. What a schedule means and what runs stays with the product.
//!
//! [`Clock::poll`] moves a schedule on and records the [`Fire`] in one commit, so
//! no restart, second hub or change of the clocks hands out a slot twice. A fire
//! stays in [`Clock::unfinished`] until the product says it is done. After a
//! crash the product looks there and decides from its own journal.
use crate::{Error, cron::Cron};
use psys_outlets::rows::{Change, RowStore as Store, again, clear, list, named, read};
use psys_types::At;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SCHEDULES: &str = "clock/schedule/";
const FIRES: &str = "clock/fire/";
/// One poll hands out at most this many missed slots of a schedule.
const MOST_CAUGHT_UP: u32 = 1000;

/// Times are Unix milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum When {
    /// Minute, hour, day of month, month and day of week in an IANA time zone.
    Cron {
        expression: String,
        zone: String,
    },
    /// `from_ms`, then every `every_ms`, whatever the clocks on the wall do.
    Every {
        every_ms: u64,
        from_ms: u64,
    },
    Once {
        at_ms: u64,
    },
}

/// What to do with slots that passed while nothing polled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Misfire {
    /// Leave out every slot that is later than the grace period, and all but the
    /// latest 1000 within it.
    Skip,
    /// Wake once for all of them.
    CoalesceOne,
    /// Wake for each of the latest `most`, oldest first, and leave out the rest.
    CatchUp { most: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub when: When,
    pub misfire: Misfire,
    /// How late a slot may be and still count as on time.
    pub grace_ms: u64,
    /// Wake up to this much later. The delay is fixed for each schedule, so that
    /// many schedules for one time spread out and the gaps of each stay even.
    pub jitter_ms: u64,
}

impl Plan {
    /// On time within a minute, without jitter.
    #[must_use]
    pub fn new(when: When, misfire: Misfire) -> Self {
        Self {
            when,
            misfire,
            grace_ms: 60_000,
            jitter_ms: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Active,
    Paused,
    /// Final. Use a new ID to start again.
    Cancelled,
    /// No slot is left.
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub plan: Plan,
    pub standing: Standing,
    /// The next slot, before jitter.
    pub next_ms: Option<u64>,
    /// The latest slot that fired or was left out. No later one goes back before it.
    pub last_ms: Option<u64>,
    /// The latest slots that were left out.
    pub skipped: Option<Skipped>,
    /// What had passed under an earlier plan when it was replaced. The next poll
    /// hands it out, or a later one what jitter still holds back. `fired_ms` of a
    /// fire is the earliest time for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed: Option<Woken>,
}

/// Slots that passed without a wake, and are not made up for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub schedule: String,
    pub count: u64,
    pub noticed_ms: u64,
}

/// The receipt of one wake. Its ID is the same for the same slot of the same schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fire {
    pub id: String,
    pub schedule: String,
    pub scheduled_ms: u64,
    pub fired_ms: u64,
    /// Earlier slots that this wake also stands for.
    pub coalesced: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Woken {
    /// In the order of their slots.
    pub fires: Vec<Fire>,
    pub skipped: Vec<Skipped>,
}

impl Woken {
    fn add(&mut self, mut more: Self) {
        self.fires.append(&mut more.fires);
        self.skipped.append(&mut more.skipped);
    }

    fn noticed_ms(&self) -> Option<u64> {
        let fires = self.fires.iter().map(|fire| fire.fired_ms);
        let skipped = self.skipped.iter().map(|skipped| skipped.noticed_ms);
        fires.chain(skipped).min()
    }
}

fn signed(ms: u64) -> Result<i64, Error> {
    i64::try_from(ms).map_err(|_| Error::Invalid("this time is out of range"))
}

/// Slots after the epoch only. Earlier ones cannot be asked for.
fn unsigned(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or(0)
}

impl When {
    /// The first slot after `ms`.
    fn after(&self, ms: u64) -> Result<Option<u64>, Error> {
        Ok(match self {
            Self::Cron { expression, zone } => {
                let cron = Cron::parse(expression, zone)?;
                cron.next(signed(ms)?)?.map(unsigned)
            }
            Self::Every { every_ms, from_ms } if ms >= *from_ms => {
                let passed = (ms - from_ms) / (*every_ms).max(1) + 1;
                passed
                    .checked_mul(*every_ms)
                    .and_then(|span| span.checked_add(*from_ms))
            }
            Self::Every { from_ms, .. } => Some(*from_ms),
            Self::Once { at_ms } => Some(*at_ms).filter(|at| *at > ms),
        })
    }

    /// The number of slots from `first`, itself a slot, through `last`, and the latest `keep`.
    fn between(&self, first: u64, last: u64, keep: usize) -> Result<(u64, Vec<u64>), Error> {
        match self {
            Self::Cron { expression, zone } => {
                let cron = Cron::parse(expression, zone)?;
                let (count, kept) = cron.between(signed(first)?, signed(last)?, keep)?;
                Ok((count, kept.into_iter().map(unsigned).collect()))
            }
            Self::Every { every_ms, .. } => {
                let more = (last - first) / (*every_ms).max(1);
                let kept = more.saturating_sub(keep.saturating_sub(1) as u64)..=more;
                Ok((more + 1, kept.map(|n| first + n * every_ms).collect()))
            }
            Self::Once { .. } => Ok((1, vec![first])),
        }
    }
}

impl Schedule {
    fn delay(&self) -> u64 {
        let hash = Sha256::digest(self.id.as_bytes());
        let mut first = [0; 8];
        first.copy_from_slice(&hash[..8]);
        match self.plan.jitter_ms.checked_add(1) {
            Some(range) => u64::from_le_bytes(first) % range,
            None => u64::from_le_bytes(first),
        }
    }

    /// When the next slot is due.
    fn due_ms(&self) -> Option<u64> {
        (self.standing == Standing::Active).then_some(())?;
        self.next_ms?.checked_add(self.delay())
    }

    /// What an earlier plan left, unless nothing may wake now.
    fn owed(&self) -> Option<&Woken> {
        let wakes = matches!(self.standing, Standing::Active | Standing::Ended);
        self.owed.as_ref().filter(|_| wakes)
    }

    fn wake_ms(&self) -> Option<u64> {
        let owed = self.owed().and_then(Woken::noticed_ms);
        owed.into_iter().chain(self.due_ms()).min()
    }

    /// Continue with the first slot from `from` on, and always after the last one.
    fn aim(&mut self, from: u64) -> Result<(), Error> {
        let before = from.saturating_sub(1).max(self.last_ms.unwrap_or(0));
        self.next_ms = self.plan.when.after(before)?;
        if self.next_ms.is_none() && self.standing == Standing::Active {
            self.standing = Standing::Ended;
        }
        Ok(())
    }

    /// Take every slot that is due, also under an earlier plan, and choose the next
    /// one.
    fn advance(&mut self, now: u64) -> Result<Woken, Error> {
        let mut woken = Woken::default();
        if self.owed().is_some() {
            let owed = self.owed.take().unwrap_or_default();
            let (ready, later) = owed
                .fires
                .into_iter()
                .partition(|fire| fire.fired_ms <= now);
            (woken.fires, woken.skipped) = (ready, owed.skipped);
            for fire in &mut woken.fires {
                fire.fired_ms = now;
            }
            if !Vec::is_empty(&later) {
                self.owed = Some(Woken {
                    fires: later,
                    skipped: Vec::new(),
                });
            }
        }
        if self.due_ms().is_some_and(|due| due <= now) {
            woken.add(self.take(now - self.delay(), now)?);
        }
        Ok(woken)
    }

    fn fire(&self, slot: u64, fired_ms: u64, coalesced: u64) -> Fire {
        Fire {
            id: format!("{}@{slot}", self.id),
            schedule: self.id.clone(),
            scheduled_ms: slot,
            fired_ms,
            coalesced,
        }
    }

    fn leave_out(&mut self, count: u64, now: u64) -> Skipped {
        let skipped = Skipped {
            schedule: self.id.clone(),
            count,
            noticed_ms: now,
        };
        self.skipped = Some(skipped.clone());
        skipped
    }

    /// Keep the slots through `now` for the next polls, before another plan comes.
    fn owe(&mut self, now: u64) -> Result<(), Error> {
        let mut passed = match now.checked_sub(self.delay()) {
            Some(until) => self.take(until, now)?,
            None => Woken::default(),
        };
        // Jitter still holds these back. Each was not missed and keeps its own time.
        if let Some(first) = self.next_ms.filter(|first| *first <= now) {
            let most = MOST_CAUGHT_UP as usize;
            let (count, slots) = self.plan.when.between(first, now, most)?;
            let Some(latest) = slots.last().copied() else {
                return Err(Error::Damaged(format!("{SCHEDULES}{}", self.id)));
            };
            let left_out = count - slots.len() as u64;
            let delay = self.delay();
            let held = slots.into_iter();
            let held = held.map(|slot| self.fire(slot, slot.saturating_add(delay), 0));
            passed.fires.extend(held);
            if left_out > 0 {
                passed.skipped.push(self.leave_out(left_out, now));
            }
            self.last_ms = Some(latest);
            self.aim(latest)?;
        }
        if passed != Woken::default() {
            self.owed.get_or_insert_default().add(passed);
        }
        Ok(())
    }

    /// Take the slots through `until` by the misfire rule of the plan.
    fn take(&mut self, until: u64, now: u64) -> Result<Woken, Error> {
        let mut woken = Woken::default();
        let Some(first) = self.next_ms.filter(|first| *first <= until) else {
            return Ok(woken);
        };
        let keep = match self.plan.misfire {
            Misfire::CatchUp { most } => most as usize,
            Misfire::Skip => MOST_CAUGHT_UP as usize,
            Misfire::CoalesceOne => 1,
        };
        let (count, mut slots) = self.plan.when.between(first, until, keep)?;
        let Some(latest) = slots.last().copied() else {
            return Err(Error::Damaged(format!("{SCHEDULES}{}", self.id)));
        };
        if self.plan.misfire == Misfire::Skip {
            slots.retain(|slot| until - slot <= self.plan.grace_ms);
        }
        let left_out = count - slots.len() as u64;
        let coalesced = if self.plan.misfire == Misfire::CoalesceOne {
            left_out
        } else {
            0
        };
        woken.fires = slots
            .into_iter()
            .map(|slot| self.fire(slot, now, coalesced))
            .collect();
        if left_out > coalesced {
            woken.skipped.push(self.leave_out(left_out, now));
        }
        self.last_ms = Some(latest);
        self.aim(latest)?;
        Ok(woken)
    }
}

/// The scheduler. It starts no timer: ask [`Clock::next_wake`] how long to sleep.
#[derive(Clone, Copy)]
pub struct Clock<'a> {
    store: &'a dyn Store,
}

impl<'a> Clock<'a> {
    #[must_use]
    pub fn new(store: &'a dyn Store) -> Self {
        Self { store }
    }

    /// Create a schedule or change its plan. The same plan again changes nothing,
    /// so a product can declare its schedules at every start without losing a
    /// slot that passed meanwhile. Under another plan, the slots of a repeating
    /// schedule that had passed follow the misfire rule they had, and the next
    /// [`Self::poll`] hands them out. A single time that changes is moved.
    ///
    /// # Errors
    /// Refuses a plan that never comes and an ID that was cancelled.
    pub async fn put(&self, id: &str, plan: Plan, now: At) -> Result<Schedule, Error> {
        named(id)?;
        match &plan.when {
            When::Every { every_ms: 0, .. } => {
                return Err(Error::Invalid("an interval needs at least 1 ms"));
            }
            When::Every { from_ms: at, .. } | When::Once { at_ms: at } => {
                signed(*at)?;
            }
            When::Cron { .. } => {}
        }
        if let Misfire::CatchUp { most } = plan.misfire
            && !(1..=MOST_CAUGHT_UP).contains(&most)
        {
            return Err(Error::Invalid("catch up with 1 to 1000 slots"));
        }
        again!(Error, self.put_once(id, &plan, now))
    }

    async fn put_once(&self, id: &str, plan: &Plan, now: At) -> Result<Schedule, Error> {
        let key = format!("{SCHEDULES}{id}");
        let (version, mut schedule) = match read::<Schedule>(self.store, &key).await? {
            Some((_, old)) if old.standing == Standing::Cancelled => return Err(Error::Cancelled),
            Some((_, old)) if old.plan == *plan => return Ok(old),
            Some((version, old)) => (version, old),
            None => {
                let fresh = Schedule {
                    id: id.into(),
                    plan: plan.clone(),
                    standing: Standing::Active,
                    next_ms: None,
                    last_ms: None,
                    skipped: None,
                    owed: None,
                };
                (0, fresh)
            }
        };
        if schedule.standing == Standing::Active && !matches!(schedule.plan.when, When::Once { .. })
        {
            schedule.owe(now.0)?;
        }
        schedule.plan = plan.clone();
        if schedule.standing == Standing::Ended {
            schedule.standing = Standing::Active;
        }
        let from = match plan.when {
            // A single time that has passed is a missed slot, not a lost one.
            When::Once { at_ms } => now.0.min(at_ms),
            _ => now.0,
        };
        schedule.aim(from)?;
        if version == 0 && schedule.next_ms.is_none() {
            return Err(Error::Invalid("this schedule never comes"));
        }
        let change = Change::put(key, version, &schedule)?;
        self.store.commit(vec![change]).await?;
        Ok(schedule)
    }

    async fn change(
        &self,
        id: &str,
        edit: impl Fn(&mut Schedule) -> Result<(), Error>,
    ) -> Result<Schedule, Error> {
        let key = format!("{SCHEDULES}{id}");
        let once = async || {
            let Some((version, old)) = read::<Schedule>(self.store, &key).await? else {
                return Err(Error::NoSuch);
            };
            if old.standing == Standing::Cancelled {
                return Err(Error::Cancelled);
            }
            let mut new = old.clone();
            edit(&mut new)?;
            if new != old {
                let change = Change::put(key.clone(), version, &new)?;
                self.store.commit(vec![change]).await?;
            }
            Ok(new)
        };
        again!(Error, once())
    }

    /// Wake no more until [`Self::resume`].
    ///
    /// # Errors
    /// Fails if there is no such schedule or it was cancelled.
    pub async fn pause(&self, id: &str) -> Result<Schedule, Error> {
        self.change(id, |schedule| {
            // An ended one can still owe what an earlier plan left.
            let ended = schedule.standing == Standing::Ended && schedule.owed.is_some();
            if schedule.standing == Standing::Active || ended {
                schedule.standing = Standing::Paused;
            }
            Ok(())
        })
        .await
    }

    /// Go on with the next slot. Those during the pause were not missed, except
    /// for a single time, which still follows the misfire rule.
    ///
    /// # Errors
    /// Fails if there is no such schedule or it was cancelled.
    pub async fn resume(&self, id: &str, now: At) -> Result<Schedule, Error> {
        self.change(id, |schedule| {
            if schedule.standing != Standing::Paused {
                return Ok(());
            }
            schedule.standing = Standing::Active;
            match schedule.plan.when {
                When::Once { at_ms } => schedule.aim(at_ms),
                _ => schedule.aim(now.0),
            }
        })
        .await
    }

    /// End a schedule for good. Fires that were already handed out stay.
    ///
    /// # Errors
    /// Fails if there is no such schedule.
    pub async fn cancel(&self, id: &str) -> Result<(), Error> {
        let cancelled = self.change(id, |schedule| {
            schedule.standing = Standing::Cancelled;
            schedule.next_ms = None;
            schedule.owed = None;
            Ok(())
        });
        match cancelled.await {
            Ok(_) | Err(Error::Cancelled) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn schedules(&self) -> Result<Vec<Schedule>, Error> {
        let found = list(self.store, SCHEDULES).await?;
        Ok(found.into_iter().map(|(.., schedule)| schedule).collect())
    }

    /// When to poll next, if no schedule changes before.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn next_wake(&self) -> Result<Option<At>, Error> {
        let schedules = self.schedules().await?;
        Ok(schedules.iter().filter_map(Schedule::wake_ms).min().map(At))
    }

    /// Hand out everything that is due. Each slot is handed out once, ever.
    ///
    /// # Errors
    /// Fails if the store does. After [`Error::Unsure`] look at [`Self::unfinished`].
    pub async fn poll(&self, now: At) -> Result<Woken, Error> {
        again!(Error, self.poll_once(now))
    }

    async fn poll_once(&self, now: At) -> Result<Woken, Error> {
        let (mut woken, mut changes) = (Woken::default(), Vec::new());
        for (key, version, mut schedule) in list::<Schedule>(self.store, SCHEDULES).await? {
            let mut one = schedule.advance(now.0)?;
            if one == Woken::default() {
                continue;
            }
            changes.push(Change::put(key, version, &schedule)?);
            for fire in &one.fires {
                changes.push(Change::put(format!("{FIRES}{}", fire.id), 0, fire)?);
            }
            woken.fires.append(&mut one.fires);
            woken.skipped.append(&mut one.skipped);
        }
        if !changes.is_empty() {
            self.store.commit(changes).await?;
        }
        woken.fires.sort_by_key(|fire| fire.scheduled_ms);
        Ok(woken)
    }

    /// Fires that were handed out and never finished, also before a restart. The
    /// product may have run one of these: compare its ID with the journal first.
    ///
    /// # Errors
    /// Fails if the store cannot be read.
    pub async fn unfinished(&self) -> Result<Vec<Fire>, Error> {
        let mut fires: Vec<Fire> = list(self.store, FIRES)
            .await?
            .into_iter()
            .map(|(.., fire)| fire)
            .collect();
        fires.sort_by_key(|fire| fire.scheduled_ms);
        Ok(fires)
    }

    /// The product has dealt with this fire. Saying so again is harmless.
    ///
    /// # Errors
    /// Fails if the store does.
    pub async fn finish(&self, fire: &str) -> Result<(), Error> {
        Ok(clear(self.store, &format!("{FIRES}{fire}")).await?)
    }
}
