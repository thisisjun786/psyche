// SPDX-License-Identifier: AGPL-3.0-only
//! What the programs of an open session keep for later ones. Only text is kept,
//! never a running program, and only while the session is open. Every entry
//! knows what it may have been made from, so withdrawing that removes it.
use psys_outlets::script::{MAX_KEY, MAX_STORE, MAX_VALUE, StoreChanges, Stored};
use psys_types::SourceRef;
use std::collections::{BTreeMap, BTreeSet};

/// What a program or an entry was made from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Origin {
    /// Positions of the calls to `run_code` in the conversation's journal.
    pub calls: BTreeSet<u64>,
    /// Everything that the conversation held at the time, since the model that
    /// wrote the program had read it.
    pub from: BTreeSet<SourceRef>,
}

impl Origin {
    fn join(&mut self, other: &Self) {
        self.calls.extend(&other.calls);
        self.from.extend(other.from.iter().cloned());
    }
}

struct Kept {
    value: String,
    origin: Origin,
}

#[derive(Default)]
pub(super) struct Shelf {
    kept: BTreeMap<String, Kept>,
    /// A program can start before a withdrawal and end after it.
    withdrawn: BTreeSet<SourceRef>,
    /// The last position that a summary replaced.
    cut: u64,
}

impl Shelf {
    /// What a program that starts now can read, and what each value was made from.
    pub fn open(&self) -> (Stored, BTreeMap<String, Origin>) {
        let kept = self.kept.iter();
        kept.map(|(key, kept)| {
            let own = |key: &String| key.clone();
            (
                (own(key), kept.value.clone()),
                (own(key), kept.origin.clone()),
            )
        })
        .unzip()
    }

    /// Take the changes of a program that succeeded, all of them or none.
    /// `known` is what [`Self::open`] gave it.
    ///
    /// # Errors
    ///
    /// Says why nothing was kept.
    pub fn commit(
        &mut self,
        changes: StoreChanges,
        mut origin: Origin,
        known: &BTreeMap<String, Origin>,
    ) -> Result<(), &'static str> {
        if changes.set.is_empty() {
            return Ok(());
        }
        for key in &changes.read {
            if let Some(read) = known.get(key) {
                origin.join(read);
            }
        }
        if self.gone(&origin) {
            return Err("something it may hold was withdrawn while the program ran");
        }
        let size = |key: &str, value: &str| key.len() + value.len();
        let mut total = 0;
        for (key, value) in &changes.set {
            let Some(value) = value else { continue };
            if key.is_empty() || key.len() > MAX_KEY || value.len() > MAX_VALUE {
                return Err("a key or value is over its limit");
            }
            total += size(key, value);
        }
        // Another program may have filled it since this one started.
        let rest = self
            .kept
            .iter()
            .filter(|(key, _)| !changes.set.contains_key(*key));
        if total
            + rest
                .map(|(key, kept)| size(key, &kept.value))
                .sum::<usize>()
            > MAX_STORE
        {
            return Err("it is full");
        }
        for (key, value) in changes.set {
            match value {
                Some(value) => {
                    let origin = origin.clone();
                    self.kept.insert(key, Kept { value, origin });
                }
                None => {
                    self.kept.remove(&key);
                }
            }
        }
        Ok(())
    }

    fn gone(&self, origin: &Origin) -> bool {
        !origin.from.is_disjoint(&self.withdrawn)
            || origin.calls.first().is_some_and(|seq| *seq <= self.cut)
    }

    /// Drop everything that may hold any of these sources.
    pub fn withdraw(&mut self, sources: BTreeSet<SourceRef>) {
        self.withdrawn = sources;
        self.sweep();
    }

    /// Drop what was kept by calls that a summary has replaced. The model no
    /// longer sees them, and nothing says what the keys mean.
    pub fn shorten(&mut self, cut: u64) {
        self.cut = self.cut.max(cut);
        self.sweep();
    }

    fn sweep(&mut self) {
        let mut kept = std::mem::take(&mut self.kept);
        kept.retain(|_, kept| !self.gone(&kept.origin));
        self.kept = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(call: u64, sources: &[&str]) -> Origin {
        let source = |id: &&str| SourceRef {
            id: (*id).into(),
            revision: 1,
        };
        Origin {
            calls: [call].into(),
            from: sources.iter().map(source).collect(),
        }
    }

    fn set(key: &str, value: &str) -> StoreChanges {
        StoreChanges {
            set: [(key.into(), Some(value.into()))].into(),
            read: Vec::new(),
        }
    }

    fn keys(shelf: &Shelf) -> Vec<String> {
        shelf.open().0.into_keys().collect()
    }

    #[test]
    fn a_withdrawal_reaches_values_made_from_other_values() {
        let mut shelf = Shelf::default();
        let nothing = BTreeMap::new();
        shelf
            .commit(set("a", "1"), origin(5, &["secret"]), &nothing)
            .unwrap();
        shelf
            .commit(set("other", "2"), origin(6, &["plain"]), &nothing)
            .unwrap();
        let known = shelf.open().1;
        let copy = StoreChanges {
            read: vec!["a".into()],
            ..set("copy", "1")
        };
        shelf
            .commit(copy.clone(), origin(9, &["plain"]), &known)
            .unwrap();
        assert_eq!(shelf.kept["copy"].origin.calls, [5, 9].into());
        shelf.withdraw(origin(0, &["secret"]).from);
        assert_eq!(keys(&shelf), ["other"]);
        // One that read the value before cannot bring it back.
        assert!(shelf.commit(copy, origin(9, &["plain"]), &known).is_err());
        assert_eq!(keys(&shelf), ["other"]);
    }

    #[test]
    fn a_summary_drops_what_older_calls_kept() {
        let mut shelf = Shelf::default();
        let nothing = BTreeMap::new();
        shelf
            .commit(set("old", "1"), origin(5, &[]), &nothing)
            .unwrap();
        shelf
            .commit(set("new", "1"), origin(9, &[]), &nothing)
            .unwrap();
        shelf.shorten(7);
        assert_eq!(keys(&shelf), ["new"]);
    }

    #[test]
    fn a_change_over_a_limit_leaves_everything_as_it_was() {
        let mut shelf = Shelf::default();
        let nothing = BTreeMap::new();
        let large = "1".repeat(MAX_VALUE);
        let fits = MAX_STORE / (MAX_VALUE + 2);
        for n in 10..10 + fits {
            shelf
                .commit(set(&n.to_string(), &large), origin(1, &[]), &nothing)
                .unwrap();
        }
        let before = shelf.open().0;
        let mut more = set("99", &large);
        more.set.insert("10".into(), Some("2".into()));
        more.set.insert("98".into(), Some(large.clone()));
        assert_eq!(
            shelf.commit(more, origin(1, &[]), &nothing),
            Err("it is full")
        );
        for (key, value) in [
            ("", "1"),
            (&*"k".repeat(MAX_KEY + 1), "1"),
            ("a", &*format!("{large}1")),
        ] {
            assert!(
                shelf
                    .commit(set(key, value), origin(1, &[]), &nothing)
                    .is_err()
            );
        }
        assert_eq!(shelf.open().0, before);
        let gone = StoreChanges {
            set: [("10".into(), None)].into(),
            read: Vec::new(),
        };
        shelf.commit(gone, origin(1, &[]), &nothing).unwrap();
        assert_eq!(keys(&shelf).len(), fits - 1);
    }
}
