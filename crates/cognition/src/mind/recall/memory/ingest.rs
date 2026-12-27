// SPDX-License-Identifier: MIT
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
        for (line, vector) in &batch.said {
            let item = Item::Said(line.source.clone());
            if !self.fallen.contains(&line.source) && !self.slots.contains_key(&item) {
                self.insert(Document {
                    item,
                    body: Body::Line(line.clone()),
                    vector: vector.clone(),
                    norm: norm(vector),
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
            });
        }
        for (seq, verdict) in &batch.verdicts {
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
        self.dependents
            .get(source)
            .into_iter()
            .flatten()
            .any(|id| self.hidden.contains(id))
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
