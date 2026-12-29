// SPDX-License-Identifier: AGPL-3.0-only
//! How one holder's understanding of a subject changed.
use super::super::{claim::Why, ports::Kept};
use super::{is_guess_by, record};
use std::collections::{BTreeMap, BTreeSet};

/// One replacement, including the successor's explanation in its own words.
#[derive(Debug, PartialEq)]
pub struct Change<'a> {
    pub before: &'a Kept,
    pub after: &'a Kept,
    pub why: &'a str,
}

/// Readings in commit order, with one change per visible replacement.
#[derive(Debug, Default, PartialEq)]
pub struct History<'a> {
    pub present: Vec<&'a Kept>,
    pub earlier: Vec<&'a Kept>,
    pub changes: Vec<Change<'a>>,
}

/// Include parallel successors and follow grounded revisions across tag changes.
#[must_use]
pub fn history<'a>(rows: &'a [Kept], holder: &str, subject: &str) -> History<'a> {
    let mut readings: Vec<_> = rows
        .iter()
        .filter(|row| is_guess_by(&row.claim, holder))
        .collect();
    readings.sort_unstable_by_key(|row| row.seq);
    readings.dedup_by_key(|row| row.seq);

    let by_ref: BTreeMap<_, _> = readings.iter().map(|&row| (record(row.seq), row)).collect();
    let mut related = BTreeMap::<u64, Vec<u64>>::new();
    let mut pending = Vec::new();
    let mut changes = Vec::new();
    let mentions = |row: &Kept| row.claim.about.iter().any(|s| s == subject);
    for &after in &readings {
        if mentions(after) {
            pending.push(after.seq);
        }
        if let Some(link) = &after.claim.replaces
            && let Some(&before) = by_ref.get(&link.claim)
            && before.seq < after.seq
            && before.claim.fiction == after.claim.fiction
            && link.why == Why::Reread
            && (after.claim.derived_from.contains(&link.claim)
                || (mentions(before) && mentions(after)))
        {
            related.entry(before.seq).or_default().push(after.seq);
            related.entry(after.seq).or_default().push(before.seq);
            changes.push(Change {
                before,
                after,
                why: &after.claim.text,
            });
        }
    }
    let mut included = BTreeSet::new();
    while let Some(seq) = pending.pop() {
        if included.insert(seq)
            && let Some(peers) = related.get(&seq)
        {
            pending.extend(peers);
        }
    }
    changes.retain(|change| included.contains(&change.after.seq));
    let replaced: BTreeSet<_> = changes.iter().map(|c| c.before.seq).collect();
    // The view may know a successor outside this slice.
    let (earlier, present) = readings
        .into_iter()
        .filter(|row| included.contains(&row.seq))
        .partition(|row| row.replaced_by.is_some() || replaced.contains(&row.seq));
    History {
        present,
        earlier,
        changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::claim::{Claim, Kind, Moment, Replaces, Span, Why};

    fn reading(seq: u64, text: &str, previous: Option<u64>) -> Kept {
        Kept {
            seq,
            claim: Claim {
                confidence: None,
                visibility: Default::default(),
                layer: Default::default(),
                revision_state: None,
                kind: Kind::Reading,
                holder: "Ivo".into(),
                origin: None,
                text: text.into(),
                relation: None,
                about: vec!["Mara".into()],
                held: Span::default(),
                said_at: None,
                utc_offset_min: None,
                held_utc_offset_min: None,
                learned_at: Moment(0),
                fiction: false,
                always: false,
                evidence: vec![],
                derived_from: vec![],
                replaces: previous.map(|seq| Replaces {
                    claim: record(seq),
                    why: Why::Reread,
                }),
            },
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        }
    }

    #[test]
    fn parallel_successors_each_explain_their_change() {
        let mut old = reading(1, "Guess: away — because there was no reply", None);
        old.replaced_by = Some(2);
        let busy = reading(2, "Guess: busy — because the calendar is full", Some(1));
        let asleep = reading(3, "Guess: asleep — because it is late", Some(1));
        let rows = [asleep, old, busy];

        let result = history(&rows, "Ivo", "Mara");

        let [asleep, old, busy] = &rows;
        assert_eq!(result.present, [busy, asleep]);
        assert_eq!(result.earlier, [old]);
        assert_eq!(
            result.changes,
            [
                Change {
                    before: old,
                    after: busy,
                    why: &busy.claim.text,
                },
                Change {
                    before: old,
                    after: asleep,
                    why: &asleep.claim.text,
                },
            ]
        );
    }

    #[test]
    fn returning_to_an_old_reading_keeps_both_steps() {
        let rows = [
            reading(1, "Away", None),
            reading(2, "Back", Some(1)),
            reading(3, "Away", Some(2)),
        ];

        let result = history(&rows, "Ivo", "Mara");

        let [first, second, third] = &rows;
        assert_eq!(result.earlier, [first, second]);
        assert_eq!(result.present, [third]);
        assert_eq!(result.changes.len(), 2);
    }

    #[test]
    fn other_holders_subjects_and_kinds_cannot_displace_an_isolated_reading() {
        let own = reading(1, "Away", None);
        let mut other = reading(2, "Busy", Some(1));
        other.claim.holder = "alex".into();
        let mut unrelated = reading(3, "Asleep", Some(1));
        unrelated.claim.about = vec!["sam".into()];
        let mut page = reading(4, "Account", Some(1));
        page.claim.kind = Kind::Page;
        let rows = [own, other, unrelated, page];

        let result = history(&rows, "Ivo", "Mara");

        let [own, ..] = &rows;
        assert_eq!(result.present, [own]);
        assert!(result.earlier.is_empty());
        assert!(result.changes.is_empty());
    }
}
