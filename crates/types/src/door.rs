// SPDX-License-Identifier: AGPL-3.0-only
//! The four ways a person starts work. A door names an intent and grants nothing.

/// Each door has one name and the older name it still answers to.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Door {
    /// What: find out and explain.
    Dw,
    /// Understand: turn a rough request into a clear goal.
    Du,
    /// Go: carry the agreed work to a checked result.
    Dg,
    /// Check: judge a finished result.
    Dc,
}

impl Door {
    /// In the order work goes through them.
    pub const ALL: [Self; 4] = [Self::Dw, Self::Du, Self::Dg, Self::Dc];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dw => "dw",
            Self::Du => "du",
            Self::Dg => "dg",
            Self::Dc => "dc",
        }
    }

    /// The name before Brand v1.2. Commands, settings and project skills may still use it.
    #[must_use]
    pub const fn old_name(self) -> &'static str {
        match self {
            Self::Dw => "fw",
            Self::Du => "fu",
            Self::Dg => "fg",
            Self::Dc => "fc",
        }
    }

    /// The door that either name opens. Only the exact name counts.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|door| [door.name(), door.old_name()].contains(&name))
    }

    /// Whether the door only looks, so a host keeps its session from changing anything.
    #[must_use]
    pub const fn only_reads(self) -> bool {
        !matches!(self, Self::Dg)
    }
}

#[cfg(test)]
mod tests {
    use super::Door;

    #[test]
    fn both_names_open_the_same_door_and_nothing_else_does() {
        for (door, name, old) in [
            (Door::Dw, "dw", "fw"),
            (Door::Du, "du", "fu"),
            (Door::Dg, "dg", "fg"),
            (Door::Dc, "dc", "fc"),
        ] {
            assert_eq!((door.name(), door.old_name()), (name, old));
            assert_eq!(Door::parse(name), Some(door));
            assert_eq!(Door::parse(old), Some(door));
            assert_eq!(door.only_reads(), name != "dg");
        }
        for name in ["", "d", "DW", "dwsw", "fx", " dw", "dw "] {
            assert_eq!(Door::parse(name), None, "{name}");
        }
    }
}
