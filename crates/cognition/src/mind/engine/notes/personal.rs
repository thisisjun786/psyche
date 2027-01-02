// SPDX-License-Identifier: AGPL-3.0-only
//! What the person told about themselves, for a reader outside any conversation.
use super::*;
use crate::mind::{
    claim::Visibility,
    engine::peer::{Audience, Facet},
    ports::Kept,
    workspace::{Scoped, WorkspaceScope},
};
use psys_outlets::run::WorkerError;
use std::collections::BTreeSet;

/// One standing statement of the personal layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Personal {
    /// Falls with every original line the statement rests on.
    pub source: SourceRef,
    pub text: String,
    /// When it was said, or learned if nobody knows.
    pub known: Moment,
    pub from: Option<Moment>,
    pub to: Option<Moment>,
}

impl Personal {
    /// Whether someone at `at` could know it and it holds then.
    pub fn holds(&self, at: Moment) -> bool {
        self.known <= at
            && self.from.is_none_or(|from| from <= at)
            && self.to.is_none_or(|to| at < to)
    }
}

/// One taste that the person told more than once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recurring {
    /// The latest wording that still stands.
    pub text: String,
    /// The original lines of the person that say so, each counted once.
    pub lines: Vec<SourceRef>,
}

/// The memories a reader outside any conversation may draw on.
struct Known {
    rows: Vec<Kept>,
    /// Corrected in the editable facts, with everything made from them.
    invalid: HashSet<SourceRef>,
    /// All of `invalid` and what a later statement replaced, with everything
    /// made from those.
    gone: HashSet<SourceRef>,
    base: Arc<dyn View>,
}

fn failed(e: WorkerError) -> PlugError {
    PlugError(e.0)
}

fn unsure(e: Unsure) -> PlugError {
    PlugError(e.0)
}

fn known(claim: &Claim) -> Moment {
    claim.said_at.unwrap_or(claim.learned_at)
}

impl Engine {
    /// The person's own habits, tastes and circumstances as they stand now, latest first.
    ///
    /// Nothing said about a project is among them, not even about this engine's own
    /// workspace: a reader outside any conversation would carry it into the next one. Left
    /// out are also withdrawn, corrected, replaced and private statements, those that a
    /// later one disputes, impressions of the person, everything from fiction and what
    /// [`Engine::with_withdrawn`] leaves out. A host
    /// without workspaces never labels a statement personal and gets none.
    ///
    /// Nothing counts as delivered to a session. `None` means that the time in `cx` ran out
    /// before the memories were up to date.
    pub async fn personal(
        &self,
        owner: &Owner,
        cx: &Cx,
    ) -> Result<Option<Vec<Personal>>, PlugError> {
        let scope = Some(WorkspaceScope::nowhere());
        let Some(Known { rows, gone, .. }) = self.known(owner, cx, scope).await? else {
            return Ok(None);
        };
        let mut standing: Vec<_> = rows
            .into_iter()
            .filter(|row| {
                let claim = &row.claim;
                !gone.contains(&record(row.seq))
                    && !claim.fiction
                    && claim.visibility == Visibility::Shared
                    && !matches!(claim.kind, Kind::Reading | Kind::Page)
                    && row.undecided.iter().all(|other| *other < row.seq)
            })
            .map(|row| Personal {
                source: record(row.seq),
                known: known(&row.claim),
                from: row.claim.held.from,
                to: row.claim.held.to,
                text: row.claim.text,
            })
            .collect();
        standing.sort_by(|a, b| (b.known, &b.source).cmp(&(a.known, &a.source)));
        let mut said = HashSet::new();
        standing.retain(|one| said.insert(one.text.clone()));
        Ok(Some(standing))
    }

    /// The person's own likes and preferences that they told on at least `repetitions`
    /// separate lines, and never fewer than two, latest first.
    ///
    /// Only an opinion that the person holds and shares and that still stands counts. A host
    /// with workspaces gets the personal layer alone. Statements that say the same thing are
    /// counted together. A copy or a relay of a line adds nothing, and neither does anything
    /// said before the person took it back. Tastes that a [`Dreamer`](super::peer::Dreamer)
    /// concluded from enough lines are included.
    ///
    /// This reports what the person likes. Whether anyone else should pick it up is not
    /// decided here. `None` means that the time in `cx` ran out before the memories were up
    /// to date.
    pub async fn recurring_tastes(
        &self,
        owner: &Owner,
        cx: &Cx,
        repetitions: usize,
    ) -> Result<Option<Vec<Recurring>>, PlugError> {
        let needed = repetitions.max(2);
        let now = moment(cx.now);
        let scope = self.workspace.as_ref().map(|_| WorkspaceScope::nowhere());
        let Some(all) = self.known(owner, cx, scope).await? else {
            return Ok(None);
        };
        let person = [owner.person(), self.person_label(owner)];
        let said = |row: &&Kept| {
            let claim = &row.claim;
            claim.kind == Kind::Opinion
                && person.contains(&claim.holder.as_str())
                && claim.visibility == Visibility::Shared
                && !claim.fiction
                && claim.derived_from.is_empty()
                && claim.held.from.is_none_or(|from| from <= now)
                && claim.held.to.is_none_or(|to| now < to)
                && row.replaced_by.is_none()
        };
        let mut found = Vec::new();
        for group in alike(&all.rows) {
            // A correction of the words themselves has no later statement to count from.
            if group.iter().any(|r| all.invalid.contains(&record(r.seq))) {
                continue;
            }
            let Some(since) = taken_back(&group, &all.rows) else {
                continue;
            };
            let mut standing: Vec<_> = group.into_iter().filter(said).collect();
            standing.retain(|row| since.is_none_or(|cut| (known(&row.claim), row.seq) > cut));
            standing.sort_by_key(|row| std::cmp::Reverse((known(&row.claim), row.seq)));
            let Some(latest) = standing.first() else {
                continue;
            };
            let cited: BTreeSet<_> = (standing.iter())
                .flat_map(|row| row.claim.evidence.iter().map(|quote| quote.line.clone()))
                .collect();
            if cited.len() < needed {
                continue;
            }
            let cited: Vec<_> = cited.into_iter().collect();
            let mut lines = all.base.lines(owner, &cited, 0).await.map_err(unsure)?;
            lines.retain(|line| line.person && line.of.is_none());
            lines.sort_by_key(|line| (line.at, line.place));
            let mut ids = HashSet::new();
            let lines: Vec<_> = (lines.iter())
                .filter(|line| ids.insert(&line.source.id))
                .map(|line| SourceRef::from(&line.source))
                .collect();
            if lines.len() >= needed {
                let text = latest.claim.text.clone();
                found.push((known(&latest.claim), Recurring { text, lines }));
            }
        }
        let cards = self.peer_cards(owner, Audience::Answer, now).await;
        for (_, entry) in cards
            .map_err(failed)?
            .into_iter()
            .flat_map(|c| c.person.entries)
        {
            let lines: Vec<_> = (entry.evidence.iter())
                .map(|support| SourceRef::from(&support.line))
                .collect();
            let told = |one: &Recurring| lines.iter().all(|line| one.lines.contains(line));
            // What happened in an imagined world is no habit of the person.
            if entry.kind == Facet::Taste
                && !entry.evidence.iter().any(|support| support.fiction)
                && lines.len() >= needed
                && !found.iter().any(|(_, one)| told(one))
            {
                let text = entry.text;
                found.push((entry.learned_at, Recurring { text, lines }));
            }
        }
        found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        Ok(Some(found.into_iter().map(|(_, one)| one).collect()))
    }

    async fn known(
        &self,
        owner: &Owner,
        cx: &Cx,
        scope: Option<WorkspaceScope>,
    ) -> Result<Option<Known>, PlugError> {
        if stopped(cx) {
            return Ok(None);
        }
        let left = Duration::from_millis(cx.deadline.0.saturating_sub(cx.now.0));
        let budget = NoteBudget {
            deadline: crate::mind::now() + left,
            embed_by: None,
        };
        let current = self.follow_ended(owner, &cx.cancel, Some(budget)).await;
        if current.map_err(failed)?.is_none() {
            return Ok(None);
        }
        // A correction in the editable facts reaches statements made from the same words.
        let replaced = match &self.short_facts {
            Some(facts) => match facts.prepare(owner, "", None, cx, Some(0)).await? {
                Some(delivery) => delivery.corrections,
                None => return Ok(None),
            },
            None => vec![],
        };
        let invalid = self.corrected_claims(owner, &replaced).await?;
        let ledger = self.ledger(owner).await.map_err(failed)?;
        let ids: Vec<_> = ledger
            .rows
            .iter()
            .filter(|row| row.proposal.kind == super::super::kind::CLAIM)
            .map(|row| row.seq)
            .collect();
        let base = self.recall_view(owner).await.map_err(failed)?;
        let rows = Scoped::new(base.clone(), scope, self.withdrawn.clone())
            .recallable_at(owner, &ids, None)
            .await
            .map_err(unsure)?;
        // An interpretation falls with what it was made from.
        let gone = rows
            .iter()
            .filter(|row| row.replaced_by.is_some())
            .map(|row| record(row.seq))
            .chain(invalid.iter().cloned())
            .collect();
        let gone = crate::mind::edit::dependents(&ledger.rows, gone);
        self.remember(owner, ledger);
        Ok(Some(Known {
            rows,
            invalid,
            gone,
            base,
        }))
    }
}

/// Statements that say the same thing, directly or through one another.
fn alike(rows: &[Kept]) -> Vec<Vec<&Kept>> {
    let by_seq: BTreeMap<_, _> = rows.iter().map(|row| (row.seq, row)).collect();
    let mut links = BTreeMap::<u64, Vec<u64>>::new();
    for row in rows {
        for other in &row.repeats {
            links.entry(row.seq).or_default().push(*other);
            links.entry(*other).or_default().push(row.seq);
        }
    }
    let mut seen = HashSet::new();
    let mut groups = Vec::new();
    for &first in by_seq.keys() {
        let mut group = Vec::new();
        let mut stack = vec![first];
        while let Some(seq) = stack.pop() {
            if let Some(&row) = by_seq.get(&seq)
                && seen.insert(seq)
            {
                group.push(row);
                stack.extend(links.get(&seq).into_iter().flatten());
            }
        }
        if !group.is_empty() {
            groups.push(group);
        }
    }
    groups
}

/// The last statement outside the group that replaced or disputes one of it:
/// `Some(None)` if there is none, and `None` if its time is unknown.
fn taken_back(group: &[&Kept], rows: &[Kept]) -> Option<Option<(Moment, u64)>> {
    let inside: HashSet<_> = group.iter().map(|row| row.seq).collect();
    let against = group.iter().flat_map(|row| {
        let later = row.undecided.iter().filter(|other| **other > row.seq);
        row.replaced_by.iter().chain(later)
    });
    let mut last = None;
    for seq in against.filter(|seq| !inside.contains(seq)) {
        let row = rows.iter().find(|row| row.seq == *seq)?;
        last = last.max(Some((known(&row.claim), row.seq)));
    }
    Some(last)
}
