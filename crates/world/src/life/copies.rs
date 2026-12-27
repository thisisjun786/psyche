// SPDX-License-Identifier: MIT
//! Outside words can be taken back. What a model wrote down of them word for word could
//! not be taken back with them, so it is never recorded.
use super::ledger::*;
use crate::draw::memory;
use serde::Serialize;

pub(super) struct Outside<'a> {
    /// Every text that reached the characters from outside.
    words: Vec<&'a str>,
    /// What the world itself says already. Saying it again copies nobody.
    own: Vec<&'a str>,
}

impl<'a> Outside<'a> {
    pub(super) fn new(setting: &'a Setting, life: &'a Life) -> Self {
        let posts = life.posts.values().filter(|p| p.source.is_some());
        let told = life.known.values().flatten();
        let told = told.filter(|k| matches!(k.how, How::Told { .. }));
        let mut own: Vec<&str> = setting.places.iter().map(|p| p.name.as_str()).collect();
        own.extend(setting.cast.iter().map(|c| c.name.as_str()));
        for plan in life.plans.values() {
            own.push(&plan.aim);
            own.extend(plan.next.iter().map(|n| n.what.as_str()));
        }
        let tries = life.days.values().flat_map(|d| &d.tries);
        own.extend(tries.map(|t| t.what.as_str()));
        Self {
            words: posts
                .map(|p| p.text.as_str())
                .chain(told.map(|k| k.what.as_str()))
                .collect(),
            own,
        }
    }

    pub(super) fn copied_in(&self, written: &impl Serialize) -> bool {
        // What cannot be read cannot be shown to be free of them.
        serde_json::to_value(written).map_or(true, |v| {
            let copied = |w: &&str| memory::copied(&v, &[w], &self.own);
            self.words.iter().any(copied)
        })
    }
}

/// Leaves out each thing that holds a copy, and nothing else.
pub(super) fn leave_out(body: &mut Body, words: &Outside<'_>) {
    match body {
        Body::Wake(w) => {
            w.tries.retain(|t| !words.copied_in(t));
            w.plans.retain(|p| !words.copied_in(p));
            w.comments.retain(|c| !words.copied_in(c));
        }
        Body::Rethink(r) => {
            r.tries.retain(|t| !words.copied_in(t));
            r.plans.retain(|p| !words.copied_in(p));
        }
        Body::Sleep(s) => {
            s.went.retain(|w| !words.copied_in(w));
            s.shifts.retain(|x| !words.copied_in(x));
            s.matters.retain(|m| !words.copied_in(m));
            s.summary.take_if(|t| words.copied_in(t));
            s.post.take_if(|t| words.copied_in(t));
        }
        Body::Turn(t) => {
            if let Some(w) = &mut t.words {
                w.offer.take_if(|o| words.copied_in(o));
            }
            t.words.take_if(|w| words.copied_in(w));
        }
        Body::Close(c) => {
            c.what.take_if(|t| words.copied_in(t));
            c.sides.retain(|s| !words.copied_in(s));
        }
        Body::Chat(c) => {
            c.what.take_if(|t| words.copied_in(t));
        }
        Body::Tick(_) | Body::Open(_) | Body::In(_) | Body::Talked(_) | Body::Gap(_) => {}
    }
}
