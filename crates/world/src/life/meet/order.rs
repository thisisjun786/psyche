// SPDX-License-Identifier: AGPL-3.0-only
//! Who speaks when three or more are in one talk, and when it is over. Everything follows from
//! the lines so far, so a restart comes to the same order without asking a model.
use super::last;
use crate::life::{
    group::{Order, Speaker, overdue},
    ledger::*,
};
use std::collections::BTreeSet;

/// Who has not had the last turn that everyone gets once somebody leaves.
fn farewell(r: &Running) -> Option<Vec<&AgentId>> {
    let leaves = |t: &Turn| t.words.as_ref().is_some_and(|w| w.leaves);
    let at = r.turns.iter().position(leaves)?;
    let gone: BTreeSet<_> = r.turns[at..].iter().map(|t| &t.agent).collect();
    let people = r.open.encounter.people();
    Some(people.filter(|id| !gone.contains(id)).collect())
}

pub(super) fn ending(setting: &Setting, r: &Running) -> Option<Ending> {
    let size = r.open.encounter.people().count();
    // A line taken back stands between two silences.
    let quiet = (r.turns.iter().rev().zip((0..=last(r)).rev()))
        .take_while(|(t, n)| t.n == *n && t.words.is_none());
    if farewell(r).is_some_and(|left| left.is_empty()) {
        Some(Ending::Left)
    } else if quiet.count() >= size {
        Some(Ending::Silent)
    } else if last(r) >= setting.rules.turns {
        Some(Ending::Limit)
    } else {
        None
    }
}

/// The next speaker. Whoever waited too long goes first, then whom the last line calls by name,
/// then a draw among the rest. Nobody follows themselves.
pub(super) fn next(setting: &Setting, r: &Running) -> Option<AgentId> {
    let people: Vec<_> = r.open.encounter.people().map(String::as_str).collect();
    let spoke: Vec<_> = r.turns.iter().map(|t| t.agent.as_str()).collect();
    let previous = spoke.last().copied();
    let left = farewell(r);
    let may = |id: &str| {
        Some(id) != previous
            && left
                .as_ref()
                .is_none_or(|left| left.iter().any(|l| *l == id))
    };
    if let Some(id) = overdue(
        people.iter().copied().filter(|id| may(id)),
        people.len(),
        &spoke,
    ) {
        return Some(id.into());
    }
    let seats: Vec<_> = people
        .iter()
        .map(|id| Speaker {
            agent: id,
            active: may(id),
            probability: 1.0,
        })
        .collect();
    let said = r.turns.last().and_then(|t| t.words.as_ref());
    let order = Order::Free {
        text: said.map_or("", |words| words.say.as_str()),
        previous,
    };
    let turns = setting.group_turns(&seats, order, draws(&r.open.meeting, last(r)));
    turns.speakers().first().map(|id| (*id).to_owned())
}

/// The same numbers for the same turn of the same talk.
fn draws(meeting: &str, n: u32) -> impl FnMut() -> u32 {
    let mix = |state: u64, byte: u8| (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    let bytes = meeting.bytes().chain(n.to_le_bytes());
    let mut state = bytes.fold(0xcbf2_9ce4_8422_2325, mix);
    move || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (state ^ (state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed >> 32) as u32
    }
}
