// SPDX-License-Identifier: AGPL-3.0-only
//! Which parts of behavior a core turns on.

/// Three independent parts. A core picks any combination, and no kind of
/// product decides it in advance. A part that is off writes no record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parts {
    /// The person's rules and the judgment of when to step in.
    pub rules_and_intervention: bool,
    /// The agent's own preferences, perspective and growth.
    pub self_preference_and_growth: bool,
    /// Mood, closeness and how the two address each other.
    pub mood_and_closeness: bool,
}

impl Parts {
    pub const NONE: Self = Self {
        rules_and_intervention: false,
        self_preference_and_growth: false,
        mood_and_closeness: false,
    };
    pub const ALL: Self = Self {
        rules_and_intervention: true,
        self_preference_and_growth: true,
        mood_and_closeness: true,
    };
}
