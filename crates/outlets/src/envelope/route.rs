// SPDX-License-Identifier: AGPL-3.0-only
//! Where work enters: four doors, seven targets and nine methods. A route only
//! says what kind of work this is. It opens no tool and asks nobody anything.
use psys_types::Door;
use serde::{Deserialize, Serialize};

macro_rules! named {
    ($(#[$about:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $key:literal,)+ }) => {
        $(#[$about])*
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$doc])* $variant,)+ }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $key,)+ }
            }

            /// Only the exact name counts.
            #[must_use]
            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|one| one.name() == name)
            }
        }
    };
}

named! {
    /// What the work is about. It says what has to stay true and never changes the door.
    Target {
        /// Facts, numbers and data.
        Record = "record",
        /// Texts, drafts included.
        Document = "document",
        /// Pictures, sound and video.
        Media = "media",
        Code = "code",
        /// Computers, services and settings.
        Device = "device",
        /// Plans, policies and decisions.
        Plan = "plan",
        /// Orders, bookings, payments and promises to others.
        Transaction = "transaction",
    }
}

named! {
    /// How the work is done. Each method belongs to one door.
    Method {
        Find = "find",
        Research = "research",
        Diagnose = "diagnose",
        Decide = "decide",
        Design = "design",
        Write = "write",
        /// Act on something that exists: change, run, send.
        Change = "change",
        Review = "review",
        Verify = "verify",
    }
}

impl Target {
    /// What a result of this kind has to keep.
    #[must_use]
    pub const fn keep(self) -> &'static str {
        match self {
            Self::Record => {
                "sources, period, units, gaps, duplicates and what was left out on purpose"
            }
            Self::Document => "reader, format and place, the version that applies, facts and names",
            Self::Media => {
                "source version, what to change and what to keep, specification and quality"
            }
            Self::Code => "base version, behavior to change and to keep, and where it is checked",
            Self::Device => {
                "the exact target, its live state, what else is affected and the way back"
            }
            Self::Plan => {
                "assumptions, limits, who answers for it, alternatives and what would change it"
            }
            Self::Transaction => {
                "counterparty, time zone, items, amount, account and the stage reached"
            }
        }
    }

    /// A result that looks right and is not.
    #[must_use]
    pub const fn reject(self) -> &'static str {
        match self {
            Self::Record => "the total matches because a missing row cancels a duplicate",
            Self::Document => "the text changed and the attached file is still the old one",
            Self::Media => "the extension is right and the sound is out of sync",
            Self::Code => "a separate sample passes and the real entry point fails",
            Self::Device => "it is listed as installed and does not open on that device",
            Self::Plan => "acting today on a decision that is due tomorrow",
            Self::Transaction => "the booking page opened and nobody holds the seats",
        }
    }
}

impl Method {
    #[must_use]
    pub const fn door(self) -> Door {
        match self {
            Self::Find | Self::Research | Self::Diagnose => Door::Dw,
            Self::Decide | Self::Design => Door::Du,
            Self::Write | Self::Change => Door::Dg,
            Self::Review | Self::Verify => Door::Dc,
        }
    }

    /// Where the method ends.
    #[must_use]
    pub const fn ends(self) -> &'static str {
        match self {
            Self::Find => "the original and its version are located",
            Self::Research => "every claim has a source and the gaps are named",
            Self::Diagnose => "the cause is told apart from its rivals; no fix is chosen",
            Self::Decide => "one option is chosen, with what would change the choice",
            Self::Design => "order, limits and checks are set",
            Self::Write => "the new result was opened and read back",
            Self::Change => "the target was read back after the change",
            Self::Review => "each finding names the criterion it fails",
            Self::Verify => "the claim is met, not met or undecided",
        }
    }
}

/// A door, and a method and target if they are known. Small talk has no route.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Route {
    #[serde(with = "door")]
    door: Door,
    method: Option<Method>,
    target: Option<Target>,
}

impl Route {
    #[must_use]
    pub const fn door(door: Door, target: Option<Target>) -> Self {
        Self {
            door,
            method: None,
            target,
        }
    }

    /// The method decides the door, so the two never disagree.
    #[must_use]
    pub const fn method(method: Method, target: Option<Target>) -> Self {
        Self {
            door: method.door(),
            method: Some(method),
            target,
        }
    }

    #[must_use]
    pub const fn opens(&self) -> Door {
        self.door
    }

    #[must_use]
    pub const fn how(&self) -> Option<Method> {
        self.method
    }

    #[must_use]
    pub const fn what(&self) -> Option<Target> {
        self.target
    }
}

/// A door is stored under its name. The older names still read.
mod door {
    use psys_types::Door;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(door: &Door, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(door.name())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Door, D::Error> {
        let name = String::deserialize(input)?;
        Door::parse(&name).ok_or_else(|| D::Error::custom("unknown door"))
    }
}
