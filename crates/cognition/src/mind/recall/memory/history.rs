// SPDX-License-Identifier: MIT
use super::{Body, HashSet, Index, Item, Kept, Ref, Said, Standing};
use std::collections::{BTreeMap, BTreeSet};

impl Kept {
    /// Order a connected history by all standing replacement edges. A redrawn
    /// predecessor may have been committed after every one of its successors.
    pub fn order_versions(rows: &mut [Self], edges: impl IntoIterator<Item = (u64, u64)>) {
        let mut incoming: BTreeMap<_, usize> = rows.iter().map(|row| (row.seq, 0)).collect();
        let mut next = BTreeMap::<u64, BTreeSet<u64>>::new();
        for (a, b) in edges {
            if incoming.contains_key(&a)
                && let Some(count) = incoming.get_mut(&b)
                && next.entry(a).or_default().insert(b)
            {
                *count += 1;
            }
        }
        // Choose a ready predecessor first, breaking ties by sequence. Even
        // contradictory cycles have a deterministic exit and lose no rows.
        let mut pending: BTreeSet<_> = incoming.iter().map(|(&n, &count)| (count, n)).collect();
        let mut order = BTreeMap::new();
        while let Some((_, n)) = pending.pop_first() {
            order.insert(n, order.len());
            incoming.remove(&n);
            for child in next.get(&n).into_iter().flatten() {
                if let Some(count) = incoming.get_mut(child) {
                    pending.remove(&(*count, *child));
                    *count -= 1;
                    pending.insert((*count, *child));
                }
            }
        }
        rows.sort_unstable_by_key(|row| order[&row.seq]);
    }
}

impl Index {
    pub(super) fn versions(&self, seq: u64) -> Vec<Kept> {
        let mut seen = BTreeSet::new();
        let mut pending = vec![seq];
        let mut edges = Vec::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            for edge in self.standing(id, None) {
                if matches!(edge.standing, Standing::Replaces(_)) {
                    pending.push(edge.peer(id));
                    if edge.earlier == id {
                        edges.push((id, edge.later));
                    }
                }
            }
        }
        let mut rows = self.kept(&seen.into_iter().collect::<Vec<_>>());
        Kept::order_versions(&mut rows, edges);
        rows
    }

    pub(super) fn kept(&self, seqs: &[u64]) -> Vec<Kept> {
        let mut requested = HashSet::new();
        let mut results = Vec::new();
        for &seq in seqs {
            let Some(original) = self.claim(seq) else {
                continue;
            };
            if !requested.insert(seq) {
                continue;
            }
            let mut undecided = BTreeSet::new();
            let mut repeats = BTreeSet::new();
            for edge in self.standing(seq, None) {
                match edge.standing {
                    Standing::Undecided => {
                        undecided.insert(edge.peer(seq));
                    }
                    Standing::Repeats => {
                        repeats.insert(edge.peer(seq));
                    }
                    Standing::Together | Standing::Replaces(_) => {}
                }
            }
            let mut claim = original.clone();
            claim.evidence.retain(|q| !self.fallen.contains(&q.line));
            results.push(Kept {
                seq,
                claim,
                replaced_by: self.state(seq, original, None).successor,
                undecided: undecided.into_iter().collect(),
                repeats: repeats.into_iter().collect(),
            });
        }
        results
    }

    pub(super) fn lines(&self, of: &[Ref], around: usize) -> Vec<Said> {
        let centers: HashSet<_> = of.iter().collect();
        let mut sessions = BTreeMap::<&str, Vec<&Said>>::new();
        for source in &centers {
            if let Some(doc) = self.doc(&Item::Said((*source).clone()))
                && let Body::Line(line) = &doc.body
            {
                sessions.entry(&line.session).or_default();
            }
        }
        if sessions.is_empty() {
            return Vec::new();
        }
        for doc in self.docs.iter().flatten() {
            if let Body::Line(line) = &doc.body
                && let Some(lines) = sessions.get_mut(line.session.as_str())
            {
                lines.push(line);
            }
        }
        let mut answer = Vec::new();
        for lines in sessions.values_mut() {
            lines.sort_unstable_by_key(|line| (line.place, &line.source));
            let mut emitted = 0;
            for (i, line) in lines.iter().enumerate() {
                if centers.contains(&line.source) {
                    let start = emitted.max(i.saturating_sub(around));
                    emitted = i.saturating_add(around).saturating_add(1).min(lines.len());
                    answer.extend(lines[start..emitted].iter().copied().cloned());
                }
            }
        }
        answer
    }
}
