// SPDX-License-Identifier: AGPL-3.0-only
//! Mood and closeness as a sum of recorded changes. Whole numbers and the
//! ledger's own times make every replay equal, without a model. The amounts
//! stay in here: callers read words and never a number.
use psys_types::At;
use serde::{Deserialize, Serialize};
use std::fmt;

/// The decay rule of a new change. A change keeps the rule it was saved with,
/// so a later rule never rewrites the past.
pub const DECAY: u32 = 1;

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Amounts count milliseconds until they have faded.
const MOOD_STEP: i64 = 16 * 60 * 60 * 1000;
const MOOD_FULL: i64 = 3 * MOOD_STEP;
const CLOSE_STEP: i64 = 10 * DAY;
const CLOSE_FULL: i64 = 36 * CLOSE_STEP;

/// A colour of the agent's own mood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shade {
    Glad,
    Low,
    Tense,
    Concerned,
}

const SHADES: [Shade; 4] = [Shade::Glad, Shade::Low, Shade::Tense, Shade::Concerned];

/// How well the agent and somebody know each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    Strained,
    New,
    Familiar,
    Close,
}

/// A change was saved under a rule that this version does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownRule(pub u32);

fn fade(amount: i64, from: At, to: At) -> i64 {
    let passed = i64::try_from(to.0.saturating_sub(from.0)).unwrap_or(i64::MAX);
    amount.signum() * amount.abs().saturating_sub(passed).max(0)
}

fn known(rule: u32) -> Result<(), UnknownRule> {
    if rule == DECAY {
        Ok(())
    } else {
        Err(UnknownRule(rule))
    }
}

/// The mood at one moment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Mood {
    amounts: [i64; SHADES.len()],
    at: At,
}

impl Default for Mood {
    fn default() -> Self {
        Self {
            amounts: [0; SHADES.len()],
            at: At(0),
        }
    }
}

impl Mood {
    fn pass(&mut self, to: At) {
        for amount in &mut self.amounts {
            *amount = fade(*amount, self.at, to);
        }
        self.at = At(self.at.0.max(to.0));
    }

    /// Replay one change. Gladness lifts what weighs down, and the reverse.
    pub(crate) fn shift(
        &mut self,
        shade: Shade,
        steps: i8,
        at: At,
        rule: u32,
    ) -> Result<(), UnknownRule> {
        known(rule)?;
        self.pass(at);
        let by = i64::from(steps.clamp(-3, 3)) * MOOD_STEP;
        for (other, amount) in SHADES.into_iter().zip(&mut self.amounts) {
            let change = match (other == shade, shade, other) {
                (true, ..) => by,
                (false, Shade::Glad, _) | (false, _, Shade::Glad) => -by.max(0) / 2,
                _ => 0,
            };
            *amount = (*amount + change).clamp(0, MOOD_FULL);
        }
        Ok(())
    }

    pub(crate) fn at(mut self, now: At) -> Self {
        self.pass(now);
        self
    }

    /// The strongest shade and whether it is strong, if any still shows.
    pub fn shade(&self) -> Option<(Shade, bool)> {
        let shades = SHADES.into_iter().zip(self.amounts);
        let shown = shades.filter(|(_, amount)| *amount >= MOOD_STEP / 4);
        // The first of equals wins, so every replay picks the same one.
        let top = shown.reduce(|top, next| if next.1 > top.1 { next } else { top });
        top.map(|(shade, amount)| (shade, amount > MOOD_STEP * 3 / 2))
    }
}

impl fmt::Debug for Mood {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Mood").field(&self.shade()).finish()
    }
}

/// How close the agent is to one other, at one moment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Closeness {
    amount: i64,
    at: At,
}

impl Default for Closeness {
    fn default() -> Self {
        Self {
            amount: 0,
            at: At(0),
        }
    }
}

impl Closeness {
    pub(crate) fn shift(&mut self, steps: i8, at: At, rule: u32) -> Result<(), UnknownRule> {
        known(rule)?;
        *self = self.at(at);
        let by = i64::from(steps.clamp(-3, 3)) * CLOSE_STEP;
        self.amount = (self.amount + by).clamp(-CLOSE_FULL, CLOSE_FULL);
        Ok(())
    }

    /// Both warmth and strain fade while nothing happens.
    pub(crate) fn at(self, now: At) -> Self {
        Self {
            amount: fade(self.amount, self.at, now),
            at: At(self.at.0.max(now.0)),
        }
    }

    pub fn band(&self) -> Band {
        match self.amount / (CLOSE_STEP / 2) {
            ..=-3 => Band::Strained,
            -2..=5 => Band::New,
            6..=23 => Band::Familiar,
            _ => Band::Close,
        }
    }
}

impl fmt::Debug for Closeness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Closeness").field(&self.band()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60 * 1000;

    #[test]
    fn a_mood_fades_and_the_other_way_lifts_it() {
        let mut mood = Mood::default();
        mood.shift(Shade::Glad, 2, At(HOUR), DECAY).unwrap();
        assert_eq!(mood.shade(), Some((Shade::Glad, true)));
        assert_eq!(mood.at(At(20 * HOUR)).shade(), Some((Shade::Glad, false)));
        assert_eq!(mood.at(At(40 * HOUR)).shade(), None);
        mood.shift(Shade::Low, 3, At(HOUR), DECAY).unwrap();
        assert_eq!(mood.shade(), Some((Shade::Low, true)));
        assert!(!format!("{mood:?}").contains(|c: char| c.is_ascii_digit()));
        // A clock that jumped back changes nothing that is already there.
        assert_eq!(mood.at(At(0)), mood);
        assert_eq!(mood.shift(Shade::Low, 1, At(HOUR), 2), Err(UnknownRule(2)));
    }

    #[test]
    fn closeness_grows_slowly_and_fades_with_time() {
        let day = 24 * HOUR;
        let mut close = Closeness::default();
        assert_eq!(close.band(), Band::New);
        for n in 1..=5 {
            close.shift(1, At(n * day), DECAY).unwrap();
        }
        assert_eq!(close.band(), Band::Familiar);
        for n in 6..=16 {
            close.shift(1, At(n * day), DECAY).unwrap();
        }
        assert_eq!(close.band(), Band::Close);
        assert_eq!(close.at(At(400 * day)).band(), Band::New);
        let mut hurt = Closeness::default();
        hurt.shift(-2, At(day), DECAY).unwrap();
        assert_eq!(hurt.band(), Band::Strained);
        assert_eq!(hurt.at(At(30 * day)).band(), Band::New);
        assert!(!format!("{close:?}").contains(|c: char| c.is_ascii_digit()));
    }
}
