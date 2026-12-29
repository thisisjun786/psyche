// SPDX-License-Identifier: AGPL-3.0-only
//! The outlets as data. `contracts/outlets.json` holds what `live` returns, and comparing it with the file of the
//! last release shows which part of the release number rises. `examples/contract` reads and writes that file.
use crate::{model::Instructions, outlets::*, *};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Contract {
    pub outlets: BTreeMap<String, OutletShape>,
    /// Every type a plug can reach from an outlet, from `Cx` or from `PlugError`.
    pub types: BTreeMap<String, Shape>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OutletShape {
    pub trial: bool,
    pub input: String,
    pub output: String,
    pub without: String,
    pub limit_ms: u64,
    pub max_chars: usize,
}
/// Names of types, by field or by variant. A variant that holds nothing has none.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Shape {
    Fields(BTreeMap<String, String>),
    Variants(BTreeMap<String, Option<String>>),
}

// The list of fields is written by hand, but the pattern and the types beside it stop compiling when it is wrong.
macro_rules! fields {
    ($t:ident { $($f:ident: $ty:ty),* $(,)? }) => {{
        #[allow(dead_code)]
        fn whole(x: $t) {
            let $t { $($f),* } = x;
            $(let _: $ty = $f;)*
        }
        (stringify!($t), Shape::Fields([$((stringify!($f), stringify!($ty))),*].map(|(f, t)| (f.into(), t.into())).into()))
    }};
}
macro_rules! variants {
    ($t:ident { $($v:ident $(($ty:ty))?),* $(,)? }) => {{
        #[allow(dead_code)]
        fn whole(x: $t) {
            match x { $($t::$v { .. } => {})* }
            $($(let _: fn($ty) -> $t = $t::$v;)?)*
        }
        let none: Option<&str> = None;
        (stringify!($t), Shape::Variants([$((stringify!($v), none$(.or(Some(stringify!($ty))))?)),*]
            .map(|(v, t)| (v.into(), t.map(Into::into))).into()))
    }};
}

fn types() -> BTreeMap<String, Shape> {
    // A plug reads these through a method or by position.
    let _: [fn(&Owner) -> &str; 3] = [Owner::product, Owner::person, Owner::agent];
    let _: fn(&Cancel) -> bool = Cancel::is_cancelled;
    let _ = async |c: &Cancel| -> () { c.cancelled().await };
    let _: fn(u64) -> At = At;
    let _: fn(String) -> Json = Json;
    let _: fn(String) -> PlugError = PlugError;
    let read = |t, f: &[(&str, &str)]| {
        let f = f.iter().map(|&(f, t)| (f.into(), t.into()));
        (t, Shape::Fields(f.collect()))
    };
    [
        read(
            "Owner",
            &[
                ("product", "String"),
                ("person", "String"),
                ("agent", "String"),
            ],
        ),
        read("Cancel", &[("is_cancelled", "bool"), ("cancelled", "()")]),
        read("At", &[("0", "u64")]),
        read("Json", &[("0", "String")]),
        read("PlugError", &[("0", "String")]),
        fields!(Cx {
            now: At,
            utc_offset_min: Option<i32>,
            deadline: At,
            cancel: Cancel
        }),
        fields!(Instructions {
            fixed: String,
            session: String
        }),
        fields!(Note {
            text: String,
            from: Vec<SourceRef>,
            seen: Seen
        }),
        fields!(SourceRef {
            id: String,
            revision: u64
        }),
        variants!(Seen {
            Everyone,
            ModelOnly
        }),
        variants!(Narrow {
            NoObjection,
            Ask(String),
            Deny(String)
        }),
        variants!(Look { Nothing, Soon }),
        variants!(How {
            Done,
            Failed,
            Blocked,
            Cut,
            Unknown
        }),
        fields!(OpeningIn {
            owner: Owner,
            session: String
        }),
        fields!(HeardIn {
            owner: Owner,
            session: String,
            words: String
        }),
        fields!(ActIn {
            owner: Owner,
            session: String,
            tool: String,
            args: Json,
            outward: bool
        }),
        fields!(ActsIn {
            owner: Owner,
            session: String,
            settled: Vec<Settled>
        }),
        fields!(Settled {
            tool: String,
            how: How
        }),
        fields!(ShorteningIn {
            owner: Owner,
            session: String
        }),
        fields!(EndedIn {
            owner: Owner,
            session: Option<String>,
            label: String
        }),
        fields!(ChildIn {
            owner: Owner,
            parent: String,
            child: String,
            how: How,
            carry: Option<Json>
        }),
        fields!(StoppedIn {
            owner: Owner,
            session: String,
            confirmed: bool
        }),
        fields!(UncertainIn {
            owner: Owner,
            session: String,
            call_id: String,
            tool: String,
            args: Json
        }),
    ]
    .map(|(name, shape)| (name.into(), shape))
    .into()
}

fn words(ty: &str) -> impl Iterator<Item = &str> {
    ty.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
}

// `alloc::vec::Vec<psyche_types::contracts::Note>` is `Vec<Note>` to a plug.
fn short(full: &str) -> String {
    let mut out = String::new();
    for part in full.split_inclusive(|c: char| !c.is_alphanumeric() && c != '_' && c != ':') {
        out.push_str(part.rsplit("::").next().unwrap_or(part));
    }
    out
}

fn outlet<O: Outlet>(_: Vec<Box<dyn Plug<O>>>) -> (String, OutletShape) {
    let shape = OutletShape {
        trial: O::TRIAL,
        input: short(std::any::type_name::<O::In>()),
        output: short(std::any::type_name::<O::Out>()),
        without: format!("{:?}", O::WITHOUT),
        limit_ms: O::LIMIT_MS,
        max_chars: O::MAX_CHARS,
    };
    (O::NAME.into(), shape)
}

/// The contract of the outlets in this build.
pub fn live() -> Contract {
    // No `..`: an outlet that is added to `Plugs` has to be added here.
    let Plugs {
        instructing,
        opening,
        heard,
        act_before,
        acts_after,
        shortening,
        ended,
        child_ended,
        stopped,
        uncertain,
        trials: _,
        declared: _,
    } = Plugs::default();
    Contract {
        outlets: [
            outlet(instructing),
            outlet(opening),
            outlet(heard),
            outlet(act_before),
            outlet(acts_after),
            outlet(shortening),
            outlet(ended),
            outlet(child_ended),
            outlet(stopped),
            outlet(uncertain),
        ]
        .into(),
        types: types(),
    }
}

/// What happened to the contract, by the part of the release number that rises for it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Bump {
    None,
    Minor,
    Major,
}
impl Bump {
    /// The number after `last`. Contract 0 promises nothing, so there every change raises the second part.
    pub fn next(self, [major, minor, patch]: [u64; 3]) -> [u64; 3] {
        match self {
            Self::None => [major, minor, patch + 1],
            Self::Major if major > 0 => [major + 1, 0, 0],
            Self::Minor | Self::Major => [major, minor + 1, 0],
        }
    }
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Change {
    pub bump: Bump,
    pub what: String,
}

impl Contract {
    // Types that only an outlet on trial uses are on trial with it.
    fn promised(&self) -> BTreeSet<&str> {
        let mut found = BTreeSet::new();
        let mut open = vec!["Cx", "PlugError"];
        for o in self.outlets.values().filter(|o| !o.trial) {
            open.extend(words(&o.input).chain(words(&o.output)));
        }
        while let Some(name) = open.pop() {
            let Some(shape) = self.types.get(name) else {
                continue;
            };
            if found.insert(name) {
                match shape {
                    Shape::Fields(f) => open.extend(f.values().flat_map(|t| words(t))),
                    Shape::Variants(v) => open.extend(v.values().flatten().flat_map(|t| words(t))),
                }
            }
        }
        found
    }
}

/// Every change since `old`, with the part it raises. A change that could break a plug or a host counts as one that
/// does. A file cannot show that the same field now means something else: that stays with the tests and a person.
pub fn compare(old: &Contract, new: &Contract) -> Vec<Change> {
    let mut out = vec![];
    let mut say = |bump, what: String| out.push(Change { bump, what });
    for (name, was) in &old.outlets {
        match new.outlets.get(name) {
            None if was.trial => {}
            None => say(Bump::Major, format!("{name} was removed")),
            Some(is) if was.trial => {
                if !is.trial {
                    say(Bump::Minor, format!("{name} is no longer on trial"));
                }
            }
            Some(is) => {
                if is.trial {
                    say(Bump::Major, format!("{name} is on trial again"));
                }
                for (part, was, is) in [
                    ("input", &was.input, &is.input),
                    ("output", &was.output, &is.output),
                    ("fallback", &was.without, &is.without),
                ] {
                    if was != is {
                        say(
                            Bump::Major,
                            format!("{name} {part} went from {was} to {is}"),
                        );
                    }
                }
                for (part, was, is) in [
                    ("limit_ms", was.limit_ms, is.limit_ms),
                    ("max_chars", was.max_chars as u64, is.max_chars as u64),
                ] {
                    if was != is {
                        let bump = if is < was { Bump::Major } else { Bump::Minor };
                        say(bump, format!("{name} {part} went from {was} to {is}"));
                    }
                }
            }
        }
    }
    for name in new.outlets.keys().filter(|n| !old.outlets.contains_key(*n)) {
        say(Bump::Minor, format!("{name} was added"));
    }
    for name in old.promised() {
        match (&old.types[name], new.types.get(name)) {
            (Shape::Fields(was), Some(Shape::Fields(is))) => {
                for (field, ty) in was {
                    match is.get(field) {
                        Some(now) if now == ty => {}
                        Some(now) => say(
                            Bump::Major,
                            format!("{name}.{field} went from {ty} to {now}"),
                        ),
                        None => say(Bump::Major, format!("{name}.{field} was removed")),
                    }
                }
                for (field, ty) in is.iter().filter(|(f, _)| !was.contains_key(*f)) {
                    if ty.starts_with("Option<") {
                        say(Bump::Minor, format!("{name}.{field} was added"));
                    } else {
                        say(
                            Bump::Major,
                            format!("{name}.{field} was added and is required"),
                        );
                    }
                }
            }
            // Code that matches on every variant stops compiling with one more as well.
            (was, Some(is)) if was != is => say(Bump::Major, format!("{name} has other variants")),
            (_, Some(_)) => {}
            (_, None) => say(Bump::Major, format!("{name} was removed")),
        }
    }
    out
}

/// The part that rises for all of these changes together.
pub fn bump(changes: &[Change]) -> Bump {
    changes.iter().map(|c| c.bump).max().unwrap_or(Bump::None)
}
