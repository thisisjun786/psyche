// SPDX-License-Identifier: AGPL-3.0-only
//! What a tool printed is no memory. A listing or a file shares words with
//! almost any question about the same project, and its bytes are large. Search
//! what was said and what was learned. Statements drawn from a tool result
//! stay, without the result itself.
use crate::mind::{
    claim::{Moment, Ref, Span, Verdict},
    ports::{Batch, Hit, Item, Kept, Mark, Said, Scope, View},
};
use psys_outlets::{BoxFuture, Owner, commit::Unsure};
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

/// How far past the limit a search looks for replacements of tool results.
const REACH: usize = 16;

pub(super) struct Spoken<'v> {
    base: &'v dyn View,
    /// Whether each line met so far is a tool result.
    actions: Mutex<HashMap<Ref, bool>>,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl<'v> Spoken<'v> {
    pub fn new(base: &'v dyn View) -> Self {
        Self {
            base,
            actions: Mutex::default(),
        }
    }

    /// Tool results must not use up the limit either, or a session full of
    /// them would hide what was said in it.
    async fn fill<'a>(
        &'a self,
        owner: &'a Owner,
        limit: usize,
        search: impl Fn(usize) -> Reply<'a, Vec<Hit>>,
    ) -> Result<Vec<Hit>, Unsure> {
        let mut ask = limit;
        loop {
            let mut hits = search(ask).await?;
            let last = hits.len() < ask || ask >= limit.saturating_mul(REACH);
            let unknown: Vec<_> = {
                let actions = self.actions.lock().unwrap_or_else(PoisonError::into_inner);
                hits.iter()
                    .filter_map(|hit| match &hit.item {
                        Item::Said(line) if !actions.contains_key(line) => Some(line.clone()),
                        _ => None,
                    })
                    .collect()
            };
            let lines = if unknown.is_empty() {
                vec![]
            } else {
                self.base.lines(owner, &unknown, 0).await?
            };
            let mut actions = self.actions.lock().unwrap_or_else(PoisonError::into_inner);
            for line in lines {
                let action = line.action();
                actions.insert(line.source, action);
            }
            hits.retain(|hit| match &hit.item {
                Item::Said(line) => actions.get(line) != Some(&true),
                Item::Claim(_) => true,
            });
            if last || hits.len() >= limit {
                hits.truncate(limit);
                return Ok(hits);
            }
            drop(actions);
            ask = ask.saturating_mul(4);
        }
    }
}

impl View for Spoken<'_> {
    fn mark<'a>(&'a self, o: &'a Owner) -> Reply<'a, Mark> {
        self.base.mark(o)
    }
    fn apply<'a>(&'a self, _: &'a Owner, _: &'a Batch) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn clear<'a>(&'a self, _: &'a Owner) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn by_meaning<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [f32],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, l, move |l| self.base.by_meaning(o, q, s, l)))
    }
    fn by_words<'a>(&'a self, o: &'a Owner, q: &'a str, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, l, move |l| self.base.by_words(o, q, s, l)))
    }
    fn by_links<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [Item],
        n: &'a [String],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, l, move |l| self.base.by_links(o, q, n, s, l)))
    }
    fn by_time<'a>(&'a self, o: &'a Owner, q: Span, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, l, move |l| self.base.by_time(o, q, s, l)))
    }
    fn claims_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        self.base.claims_at(o, q, known_by)
    }
    fn recallable_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        self.base.recallable_at(o, q, known_by)
    }
    fn verdicts<'a>(&'a self, o: &'a Owner, q: &'a [u64]) -> Reply<'a, Vec<(u64, Verdict)>> {
        self.base.verdicts(o, q)
    }
    /// Unfiltered: a judge compares a statement with the result it cites.
    /// [`super::Query::covers`] keeps the result itself out of the note.
    fn lines<'a>(&'a self, o: &'a Owner, q: &'a [Ref], around: usize) -> Reply<'a, Vec<Said>> {
        self.base.lines(o, q, around)
    }
    fn versions<'a>(&'a self, o: &'a Owner, q: u64) -> Reply<'a, Vec<Kept>> {
        self.base.versions(o, q)
    }
}
