// SPDX-License-Identifier: AGPL-3.0-only
use super::search::{norm, tokens};
use super::{Batch, Body, Claim, Document, Index, Item, Ref, record, sequence};

impl Index {
    pub(super) fn doc(&self, key: &Item) -> Option<&Document> {
        self.docs.get(*self.slots.get(key)?)?.as_ref()
    }

    pub(super) fn claim(&self, seq: u64) -> Option<&Claim> {
        match &self.doc(&Item::Claim(seq))?.body {
            Body::Claim(claim) => Some(claim),
            Body::Line(_) => None,
        }
    }

    fn insert(&mut self, doc: Document) {
        if doc.vector.is_empty() {
            self.missing.insert(doc.item.clone());
        }
        self.missing_shadow.insert(doc.item.clone());
        let slot = self.docs.len();
        let text = match &doc.body {
            Body::Claim(c) => &c.text,
            Body::Line(line) => &line.text,
        };
        for word in tokens(text) {
            self.words.entry(word).or_default().push(slot);
        }
        self.slots.insert(doc.item.clone(), slot);
        self.docs.push(Some(doc));
    }

    pub(super) fn apply(&mut self, batch: &Batch) {
        // Two journal supplements can race at the same seat mark. Decide
        // which revision survives under the same lock as insertion.
        let mut older = Vec::new();
        for (line, _) in &batch.said {
            let r = &line.source;
            let latest = self.latest.entry(r.id.clone()).or_insert(r.revision);
            if r.revision != *latest {
                older.push(Ref {
                    id: r.id.clone(),
                    revision: r.revision.min(*latest),
                });
                *latest = (*latest).max(r.revision);
            }
        }
        if !older.is_empty() {
            self.retire(&older);
        }
        for (line, vector) in &batch.said {
            let item = Item::Said(line.source.clone());
            if !self.fallen.contains(&line.source) && !self.slots.contains_key(&item) {
                self.insert(Document {
                    item,
                    body: Body::Line(line.clone()),
                    vector: vector.clone(),
                    norm: norm(vector),
                    shadow: None,
                });
            }
        }
        let mut fallen = batch.fallen.clone();
        let mut fiction = Vec::new();
        for (seq, claim, vector) in &batch.claims {
            let item = Item::Claim(*seq);
            if self.slots.contains_key(&item) || self.fallen.contains(&record(*seq)) {
                continue;
            }
            let mut claim = claim.clone();
            let live = claim
                .evidence
                .iter()
                .filter(|q| !self.fallen.contains(&q.line))
                .count();
            if claim
                .evidence
                .iter()
                .any(|q| self.retired.contains(&q.line))
            {
                self.retired.insert(record(*seq));
                fallen.push(record(*seq));
                continue;
            }
            if (!claim.evidence.is_empty() && live == 0)
                || claim.derived_from.iter().any(|r| self.fallen.contains(r))
            {
                fallen.push(record(*seq));
                continue;
            }
            self.add_inline(*seq, &claim);
            if !claim.evidence.is_empty() {
                self.evidence_count.insert(*seq, live);
                for quote in claim
                    .evidence
                    .iter()
                    .filter(|q| !self.fallen.contains(&q.line))
                {
                    self.dependents
                        .entry(quote.line.clone())
                        .or_default()
                        .push(*seq);
                }
            }
            for parent in &claim.derived_from {
                self.dependents
                    .entry(parent.clone())
                    .or_default()
                    .push(*seq);
                if sequence(parent)
                    .and_then(|id| self.claim(id))
                    .is_some_and(|c| c.fiction)
                {
                    claim.fiction = true;
                }
            }
            if claim.fiction {
                fiction.push(*seq)
            }
            self.insert(Document {
                item,
                body: Body::Claim(Box::new(claim)),
                vector: vector.clone(),
                norm: norm(vector),
                shadow: None,
            });
        }
        for (seq, verdict) in &batch.verdicts {
            if self.fallen.contains(&verdict.earlier) || self.fallen.contains(&verdict.later) {
                fallen.push(record(*seq));
                continue;
            }
            if !self.verdicts.contains_key(seq) {
                for endpoint in [&verdict.earlier, &verdict.later] {
                    self.dependents
                        .entry(endpoint.clone())
                        .or_default()
                        .push(*seq);
                }
            }
            self.add_verdict(*seq, verdict);
        }
        self.propagate(fiction);
        self.withdraw(fallen);
    }

    // A parent may arrive after a derived claim in the same replay.
    fn propagate(&mut self, mut pending: Vec<u64>) {
        while let Some(seq) = pending.pop() {
            for child in self.dependents.get(&record(seq)).into_iter().flatten() {
                if let Some(&slot) = self.slots.get(&Item::Claim(*child))
                    && let Some(Some(doc)) = self.docs.get_mut(slot)
                    && let Body::Claim(c) = &mut doc.body
                    && !c.fiction
                {
                    c.fiction = true;
                    pending.push(*child);
                }
            }
        }
    }

    pub(super) fn restrict(&mut self, holder: &str, batch: &Batch) {
        let mut hidden = Vec::new();
        let mut unshared = Vec::new();
        let mut private = Vec::new();
        for (id, _, _) in &batch.claims {
            let Some(c) = self.claim(*id) else { continue };
            let parents = || c.derived_from.iter().filter_map(sequence);
            if !c.visible_to(holder) || parents().any(|n| self.hidden.contains(&n)) {
                hidden.push(*id);
            }
            if c.visibility == crate::mind::claim::Visibility::Private
                || parents().any(|n| self.private.contains(&n))
            {
                private.push(*id);
            }
            if !c.shared() || parents().any(|n| self.unshared.contains(&n)) {
                unshared.push(*id);
            }
        }
        for (mut pending, blocked) in [
            (hidden, &mut self.hidden),
            (unshared, &mut self.unshared),
            (private, &mut self.private),
        ] {
            while let Some(id) = pending.pop() {
                if blocked.insert(id) {
                    pending.extend(
                        self.dependents
                            .get(&record(id))
                            .into_iter()
                            .flatten()
                            .copied(),
                    );
                }
            }
        }
    }

    pub(super) fn hidden_line(&self, source: &Ref) -> bool {
        if self.hidden.is_empty() {
            return false;
        }
        self.dependents
            .get(source)
            .into_iter()
            .flatten()
            .any(|id| self.hidden.contains(id))
    }

    pub(super) fn retire(&mut self, sources: &[Ref]) {
        // Retiring one quote invalidates the whole sentence. Decisions
        // also have dependents, including pages with no direct quotations.
        let mut pending = sources.to_vec();
        let mut affected = Vec::new();
        while let Some(source) = pending.pop() {
            if self.retired.insert(source.clone()) {
                pending.extend(
                    self.dependents
                        .get(&source)
                        .into_iter()
                        .flatten()
                        .copied()
                        .map(record),
                );
                affected.push(source);
            }
        }
        self.withdraw(affected);
        self.erase_copies();
    }

    fn withdraw(&mut self, mut pending: Vec<Ref>) {
        while let Some(source) = pending.pop() {
            if !self.fallen.insert(source.clone()) {
                continue;
            }
            let seq = sequence(&source);
            if let Some(id) = seq {
                self.private.remove(&id);
                self.hidden.remove(&id);
                self.unshared.remove(&id);
                self.verdicts.remove(&id);
            }
            let item = seq.map_or_else(|| Item::Said(source.clone()), Item::Claim);
            if let Some(slot) = self.slots.remove(&item) {
                self.missing.remove(&item);
                self.missing_shadow.remove(&item);
                self.docs[slot] = None;
            }
            for child in self.dependents.remove(&source).into_iter().flatten() {
                // Every derived parent is required. Direct quotes are alternatives.
                if seq.is_none()
                    && let Some(count) = self.evidence_count.get_mut(&child)
                {
                    *count = count.saturating_sub(1);
                    if *count != 0 {
                        continue;
                    }
                }
                pending.push(record(child));
            }
        }
    }
}
