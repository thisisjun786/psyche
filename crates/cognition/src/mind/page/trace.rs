// SPDX-License-Identifier: MIT
use super::{Claim, Kept, Kind, Material, record};
use crate::mind::ports::Said;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub struct Trace<'a> {
    pub claims: Vec<&'a Kept>,
    pub lines: Vec<&'a Said>,
}

/// Follow one zero-based page line through standing claims to the original
/// lines in source order. Missing claims or unsupported leaves fail closed.
pub fn trace<'a>(page: &Claim, index: usize, m: &'a Material) -> Option<Trace<'a>> {
    if page.kind != Kind::Page || page.holder != m.holder {
        return None;
    }
    let (_, suffix) = page.text.lines().nth(index)?.rsplit_once(" [")?;
    let mut pending = Vec::new();
    let ids = suffix.strip_suffix(']')?;
    for id in ids.trim_start_matches('@').split(',') {
        // Engine order projection remaps record numbers, but preserves parent order.
        let r = if ids.starts_with('@') {
            page.derived_from
                .get(id.parse::<usize>().ok()?.checked_sub(1)?)?
                .clone()
        } else {
            record(id.parse().ok()?)
        };
        if !page.derived_from.contains(&r) {
            return None;
        }
        pending.push(r);
    }
    let claims: BTreeMap<_, _> = m
        .near
        .iter()
        .chain(&m.fresh)
        .map(|k| (record(k.seq), k))
        .collect();
    let lines: BTreeMap<_, _> = m.said.iter().map(|l| (&l.source, l)).collect();
    let mut found = BTreeMap::new();
    let mut sources = BTreeSet::new();
    while let Some(r) = pending.pop() {
        let k = *claims.get(&r)?;
        if found.insert(k.seq, k).is_some() {
            continue;
        }
        let c = &k.claim;
        if c.kind == Kind::Page
            || (c.kind == Kind::Reading && c.holder != m.holder)
            || (c.fiction && !page.fiction)
        {
            return None;
        }
        for dep in &c.derived_from {
            if claims.get(dep)?.seq >= k.seq {
                return None;
            }
            pending.push(dep.clone());
        }
        let mut supported = false;
        for q in &c.evidence {
            if let Some(line) = lines.get(&q.line)
                && q.start < q.end
                && line
                    .text
                    .get(usize::try_from(q.start).ok()?..usize::try_from(q.end).ok()?)
                    .is_some()
            {
                sources.insert(&q.line);
                supported = true;
            }
        }
        if !supported && c.derived_from.is_empty() {
            return None;
        }
    }
    Some(Trace {
        claims: found.into_values().collect(),
        lines: m
            .said
            .iter()
            .filter(|l| sources.contains(&l.source))
            .collect(),
    })
}
