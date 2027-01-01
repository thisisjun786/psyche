// SPDX-License-Identifier: AGPL-3.0-only
//! Mood and closeness as a sum of recorded changes. Whole numbers and the
//! ledger's own times make every replay equal, without a model. The amounts
//! stay in here: callers read words and never a number.
//!
//! This is the only decay rule. Lachesis and every view add up through it, and
//! so does a change recorded before the canonical kinds.
use crate::{At, commit::Unsure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;

/// How an amount returns to zero. A change keeps the rule it was saved with, so
/// a later rule never rewrites the past.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum Decay {
    /// Straight down. One step of mood is gone after 16 hours and one step of
    /// closeness after 10 days.
    V1,
}

impl From<Decay> for u32 {
    fn from(decay: Decay) -> Self {
        match decay {
            Decay::V1 => 1,
        }
    }
}

impl TryFrom<u32> for Decay {
    type Error = String;
    fn try_from(version: u32) -> Result<Self, String> {
        match version {
            1 => Ok(Self::V1),
            other => Err(format!("unknown decay rule {other}")),
        }
    }
}

impl Decay {
    /// Integers only, so every machine agrees. A clock that went back changes
    /// nothing. Amounts count milliseconds until they have faded.
    fn fade(self, amount: i64, from: At, to: At) -> i64 {
        let Self::V1 = self;
        let passed = i64::try_from(to.0.saturating_sub(from.0)).unwrap_or(i64::MAX);
        amount.signum() * amount.saturating_abs().saturating_sub(passed).max(0)
    }
}

const DAY: i64 = 24 * 60 * 60 * 1000;
const MOOD_STEP: i64 = 16 * 60 * 60 * 1000;
const MOOD_FULL: i64 = 3 * MOOD_STEP;
const CLOSE_STEP: i64 = 10 * DAY;
const CLOSE_FULL: i64 = 36 * CLOSE_STEP;
/// The largest single change.
pub const STEPS: i8 = 3;

/// A colour of an agent's own mood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shade {
    Glad,
    Low,
    Tense,
    Concerned,
}

const SHADES: [Shade; 4] = [Shade::Glad, Shade::Low, Shade::Tense, Shade::Concerned];

/// How well an agent and somebody know each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    Strained,
    #[default]
    New,
    Familiar,
    Close,
}

/// The mood at one moment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Mood {
    amounts: [i64; SHADES.len()],
    at: At,
    decay: Decay,
}

impl Default for Mood {
    fn default() -> Self {
        Self {
            amounts: [0; SHADES.len()],
            at: At(0),
            decay: Decay::V1,
        }
    }
}

impl Mood {
    fn pass(&mut self, to: At) {
        for amount in &mut self.amounts {
            *amount = self.decay.fade(*amount, self.at, to);
        }
        self.at = At(self.at.0.max(to.0));
    }

    /// Replay one change. Gladness lifts what weighs down, and the reverse.
    pub fn shift(&mut self, shade: Shade, steps: i8, at: At, decay: Decay) {
        self.pass(at);
        self.decay = decay;
        let by = i64::from(steps.clamp(-STEPS, STEPS)) * MOOD_STEP;
        for (other, amount) in SHADES.into_iter().zip(&mut self.amounts) {
            let change = match (other == shade, shade, other) {
                (true, ..) => by,
                (false, Shade::Glad, _) | (false, _, Shade::Glad) => -by.max(0) / 2,
                _ => 0,
            };
            *amount = (*amount + change).clamp(0, MOOD_FULL);
        }
    }

    #[must_use]
    pub fn at(mut self, now: At) -> Self {
        self.pass(now);
        self
    }

    /// The strongest shade and whether it is strong, if any still shows.
    #[must_use]
    pub fn shade(&self) -> Option<(Shade, bool)> {
        let shades = SHADES.into_iter().zip(self.amounts);
        let shown = shades.filter(|(_, amount)| *amount >= MOOD_STEP / 4);
        // The first of equals wins, so every replay picks the same one.
        let top = shown.reduce(|top, next| if next.1 > top.1 { next } else { top });
        top.map(|(shade, amount)| (shade, amount > MOOD_STEP * 3 / 2))
    }

    /// The row of a view.
    pub(crate) fn row(self) -> Value {
        json!({"amounts": self.amounts, "at": self.at.0, "decay": self.decay})
    }

    pub(crate) fn stored(row: &Value) -> Result<Self, Unsure> {
        let Saved { amounts, at, decay } = Saved::read(row)?;
        Ok(Self {
            amounts,
            at: At(at),
            decay,
        })
    }
}

impl fmt::Debug for Mood {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Mood").field(&self.shade()).finish()
    }
}

/// How close an agent is to one other, at one moment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Closeness {
    amount: i64,
    at: At,
    decay: Decay,
}

impl Default for Closeness {
    fn default() -> Self {
        Self {
            amount: 0,
            at: At(0),
            decay: Decay::V1,
        }
    }
}

impl Closeness {
    pub fn shift(&mut self, steps: i8, at: At, decay: Decay) {
        *self = self.at(at);
        self.decay = decay;
        let by = i64::from(steps.clamp(-STEPS, STEPS)) * CLOSE_STEP;
        self.amount = (self.amount + by).clamp(-CLOSE_FULL, CLOSE_FULL);
    }

    /// Both warmth and strain fade while nothing happens.
    #[must_use]
    pub fn at(self, now: At) -> Self {
        Self {
            amount: self.decay.fade(self.amount, self.at, now),
            at: At(self.at.0.max(now.0)),
            ..self
        }
    }

    #[must_use]
    pub fn band(&self) -> Band {
        match self.amount / (CLOSE_STEP / 2) {
            ..=-3 => Band::Strained,
            -2..=5 => Band::New,
            6..=23 => Band::Familiar,
            _ => Band::Close,
        }
    }

    /// The row of a view.
    pub(crate) fn row(self) -> Value {
        json!({"amounts": [self.amount], "at": self.at.0, "decay": self.decay})
    }

    pub(crate) fn stored(row: &Value) -> Result<Self, Unsure> {
        let Saved {
            amounts: [amount],
            at,
            decay,
        } = Saved::read(row)?;
        Ok(Self {
            amount,
            at: At(at),
            decay,
        })
    }
}

impl fmt::Debug for Closeness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Closeness").field(&self.band()).finish()
    }
}

struct Saved<const N: usize> {
    amounts: [i64; N],
    at: u64,
    decay: Decay,
}

impl<const N: usize> Saved<N> {
    fn read(row: &Value) -> Result<Self, Unsure> {
        let read = || {
            let amounts = Vec::<i64>::deserialize(&row["amounts"]).ok()?;
            Some(Self {
                amounts: amounts.try_into().ok()?,
                at: row["at"].as_u64()?,
                decay: Decay::deserialize(&row["decay"]).ok()?,
            })
        };
        read().ok_or_else(|| Unsure("unreadable projection row".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60 * 1000;
    const V1: Decay = Decay::V1;

    /// The one decay rule, to the millisecond. Stored records carry its number,
    /// so a different curve needs a number of its own.
    #[test]
    fn the_first_decay_rule_never_changes() {
        let day = 24 * HOUR;
        assert_eq!(V1.fade(1_000, At(0), At(400)), 600);
        assert_eq!(V1.fade(-1_000, At(0), At(400)), -600);
        assert_eq!(V1.fade(1_000, At(0), At(1_000)), 0);
        assert_eq!(V1.fade(1_000, At(9), At(0)), 1_000);
        assert_eq!(V1.fade(i64::MIN, At(0), At(u64::MAX)), 0);
        let mut mood = Mood::default();
        mood.shift(Shade::Low, 1, At(0), V1);
        assert_eq!(mood.at(At(16 * HOUR - 1)).amounts, [0, 1, 0, 0]);
        assert_eq!(mood.at(At(16 * HOUR)).amounts, [0; 4]);
        let mut close = Closeness::default();
        close.shift(-1, At(0), V1);
        assert_eq!(close.at(At(10 * day - 1)).amount, -1);
        assert_eq!(close.at(At(10 * day)).amount, 0);
        assert!(Decay::try_from(2).is_err() && u32::from(V1) == 1);
    }

    #[test]
    fn a_mood_fades_and_the_other_way_lifts_it() {
        let mut mood = Mood::default();
        mood.shift(Shade::Glad, 2, At(HOUR), V1);
        assert_eq!(mood.shade(), Some((Shade::Glad, true)));
        assert_eq!(mood.at(At(20 * HOUR)).shade(), Some((Shade::Glad, false)));
        assert_eq!(mood.at(At(40 * HOUR)).shade(), None);
        mood.shift(Shade::Low, 3, At(HOUR), V1);
        assert_eq!(mood.shade(), Some((Shade::Low, true)));
        assert!(!format!("{mood:?}").contains(|c: char| c.is_ascii_digit()));
        // A clock that jumped back changes nothing that is already there.
        assert_eq!(mood.at(At(0)), mood);
        assert_eq!(Mood::stored(&mood.row()).unwrap(), mood);
    }

    #[test]
    fn closeness_grows_slowly_and_fades_with_time() {
        let day = 24 * HOUR;
        let mut close = Closeness::default();
        assert_eq!(close.band(), Band::New);
        for n in 1..=5 {
            close.shift(1, At(n * day), V1);
        }
        assert_eq!(close.band(), Band::Familiar);
        for n in 6..=16 {
            close.shift(1, At(n * day), V1);
        }
        assert_eq!(close.band(), Band::Close);
        assert_eq!(close.at(At(400 * day)).band(), Band::New);
        assert_eq!(Closeness::stored(&close.row()).unwrap(), close);
        let mut hurt = Closeness::default();
        hurt.shift(-2, At(day), V1);
        assert_eq!(hurt.band(), Band::Strained);
        assert_eq!(hurt.at(At(30 * day)).band(), Band::New);
        assert!(!format!("{close:?}").contains(|c: char| c.is_ascii_digit()));
    }
}
