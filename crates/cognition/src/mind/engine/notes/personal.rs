// SPDX-License-Identifier: AGPL-3.0-only
//! What the person told about themselves, for a reader outside any conversation.
use super::*;
use crate::mind::{claim::Visibility, workspace::WorkspaceScope};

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

impl Engine {
    /// The person's own habits, tastes and circumstances as they stand now, latest first.
    ///
    /// Nothing said about a project is among them, not even about this engine's own
    /// workspace: a reader outside any conversation would carry it into the next one. Left
    /// out are also withdrawn, corrected, replaced and private statements, those that a
    /// later one disputes, impressions of the person and everything from fiction. A host
    /// without workspaces never labels a statement personal and gets none.
    ///
    /// Nothing counts as delivered to a session. `None` means that the time in `cx` ran out
    /// before the memories were up to date.
    pub async fn personal(
        &self,
        owner: &Owner,
        cx: &Cx,
    ) -> Result<Option<Vec<Personal>>, PlugError> {
        let failed = |e: psys_outlets::run::WorkerError| PlugError(e.0);
        let unsure = |e: Unsure| PlugError(e.0);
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
                Some(delivery) => delivery.replaced,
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
        let rows = WorkspaceScope::nowhere()
            .view(base)
            .recallable_at(owner, &ids, None)
            .await
            .map_err(unsure)?;
        // An interpretation falls with what it was made from.
        let old = rows
            .iter()
            .filter(|row| row.replaced_by.is_some())
            .map(|row| record(row.seq))
            .chain(invalid)
            .collect();
        let old = crate::mind::edit::dependents(&ledger.rows, old);
        self.remember(owner, ledger);
        let mut standing: Vec<_> = rows
            .into_iter()
            .filter(|row| {
                let claim = &row.claim;
                !old.contains(&record(row.seq))
                    && !claim.fiction
                    && claim.visibility == Visibility::Shared
                    && !matches!(claim.kind, Kind::Reading | Kind::Page)
                    && row.undecided.iter().all(|other| *other < row.seq)
            })
            .map(|row| Personal {
                source: record(row.seq),
                known: row.claim.said_at.unwrap_or(row.claim.learned_at),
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
}
