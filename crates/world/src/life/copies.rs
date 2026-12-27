// SPDX-License-Identifier: MIT
//! Outside words can be taken back. What a model wrote down of them word for word could
//! not be taken back with them, so it is never recorded.
use super::ledger::*;
use crate::draw::memory;
use serde::Serialize;

/// Every text that reached the characters from outside.
pub(super) fn outside(life: &Life) -> Vec<&str> {
    let posts = life.posts.values().filter(|p| p.source.is_some());
    let told = life.known.values().flatten();
    posts
        .map(|p| p.text.as_str())
        .chain(
            told.filter(|k| matches!(k.how, How::Told { .. }))
                .map(|k| k.what.as_str()),
        )
        .collect()
}

pub(super) fn has(written: &impl Serialize, words: &[&str]) -> bool {
    // What cannot be read cannot be shown to be free of them.
    serde_json::to_value(written).map_or(true, |v| {
        words.iter().any(|w| memory::copied(&v, &[w], &[]))
    })
}

/// Leaves out each thing that holds a copy, and nothing else.
pub(super) fn leave_out(body: &mut Body, words: &[&str]) {
    match body {
        Body::Wake(w) => {
            w.tries.retain(|t| !has(t, words));
            w.plans.retain(|p| !has(p, words));
            w.comments.retain(|c| !has(c, words));
        }
        Body::Rethink(r) => {
            r.tries.retain(|t| !has(t, words));
            r.plans.retain(|p| !has(p, words));
        }
        Body::Sleep(s) => {
            s.went.retain(|w| !has(w, words));
            s.shifts.retain(|x| !has(x, words));
            s.matters.retain(|m| !has(m, words));
            s.summary.take_if(|t| has(t, words));
            s.post.take_if(|t| has(t, words));
        }
        Body::Turn(t) => {
            if let Some(w) = &mut t.words {
                w.offer.take_if(|o| has(o, words));
            }
            t.words.take_if(|w| has(w, words));
        }
        Body::Close(c) => {
            c.what.take_if(|t| has(t, words));
            c.sides.retain(|s| !has(s, words));
        }
        Body::Chat(c) => {
            c.what.take_if(|t| has(t, words));
        }
        Body::Tick(_) | Body::Open(_) | Body::In(_) | Body::Talked(_) | Body::Gap(_) => {}
    }
}
