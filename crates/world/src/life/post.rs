// SPDX-License-Identifier: AGPL-3.0-only
//! The timeline: posts, readers and comments.
use super::{Entry, ledger::*};

#[cfg(test)]
mod tests;

pub(super) fn apply(life: &mut Life, _before: &Life, _setting: &Setting, entry: &Entry<'_>) {
    let (author, text, at, source) = match entry.body {
        Body::Sleep(sleep) => {
            let Some(text) = &sleep.post else { return };
            (&sleep.agent, text, sleep.at, None)
        }
        Body::In(words) => {
            if !words.to.is_empty() {
                return;
            }
            (
                &words.author,
                &words.text,
                words.at,
                Some((words.source.clone(), words.revision)),
            )
        }
        Body::Wake(wake) => {
            for seq in &wake.read {
                if let Some(post) = life.posts.get_mut(seq)
                    && post.author != wake.agent
                {
                    post.read_by.insert(wake.agent.clone());
                }
            }
            for comment in &wake.comments {
                if let Some(post) = life.posts.get_mut(&comment.post)
                    && post.author != wake.agent
                    && !post.comments.iter().any(|(who, ..)| who == &wake.agent)
                {
                    post.comments
                        .push((wake.agent.clone(), wake.at, comment.text.clone()));
                }
            }
            return;
        }
        Body::Rethink(_)
        | Body::Tick(_)
        | Body::Chat(_)
        | Body::Open(_)
        | Body::Turn(_)
        | Body::Close(_)
        | Body::Talked(_)
        | Body::Gap(_) => return,
    };
    life.posts.insert(
        entry.seq,
        Post {
            author: author.clone(),
            text: text.clone(),
            at,
            source,
            comments: vec![],
            read_by: Default::default(),
        },
    );
}

/// The same recent posts go into bedtime context and its withdrawal checks.
pub(super) fn posted(life: &Life, agent: &str) -> Vec<Seq> {
    let mut ids: Vec<_> = life
        .posts
        .iter()
        .rev()
        .filter(|(_, post)| post.author == agent)
        .take(3)
        .map(|(&id, _)| id)
        .collect();
    ids.reverse();
    ids
}

pub(super) fn unread(life: &Life, agent: &str) -> Vec<Seq> {
    timeline(life, 0)
        .into_iter()
        .filter(|(_, post)| post.author != agent && !post.read_by.contains(agent))
        // One morning has room for 24 comments. Later posts stay unread
        // until the next waking, in their original publication order.
        .take(24)
        .map(|(seq, _)| seq)
        .collect()
}

/// Includes posts at the cutoff, in publication order.
pub(crate) fn timeline(life: &Life, since: Ms) -> Vec<(Seq, &Post)> {
    let mut posts: Vec<_> = life
        .posts
        .iter()
        .filter(|(_, post)| post.at >= since)
        .map(|(&seq, post)| (seq, post))
        .collect();
    posts.sort_unstable_by_key(|(seq, post)| (post.at, *seq));
    posts
}
