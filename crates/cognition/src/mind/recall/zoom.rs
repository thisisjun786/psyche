// SPDX-License-Identifier: AGPL-3.0-only
//! Show the best matches in the conversation they came from. A statement drawn
//! from one turn can miss what was asked before it or settled after it.
use super::{Evidence, Item, Query, Ranking, Ref, View};
use crate::mind::ports::Said;
use psys_outlets::outlets::SourceRef;
use std::collections::{BTreeMap, BTreeSet};

/// Matches considered while looking for distinct conversations.
const HEAD: usize = 30;

pub(super) struct Turn {
    pub line: Ref,
    /// The match that brought it. Without that match it explains nothing.
    pub of: Ref,
    /// The match itself, not a turn beside it.
    pub center: bool,
}

/// Choose the turns, the scenes of the leading matches first, and add their
/// originals to the evidence. A turn that the judge ruled out does not come back as
/// context. The others pass the same view, period, withdrawal and visible
/// range checks as every other line. The note then names each one it shows as
/// a source, so the final seat check covers them again.
pub(super) async fn load(
    view: &dyn View,
    query: &Query<'_>,
    ranking: &Ranking,
    evidence: &mut Evidence,
) -> Vec<Turn> {
    // An edition is answered from its own citations alone.
    if !query.limits.zooms() || query.scope.edition.is_some() {
        return vec![];
    }
    let mut sessions = Vec::new();
    let mut centers = Vec::new();
    for hit in ranking.hits.iter().take(HEAD) {
        if evidence.superseded(&hit.item) {
            continue;
        }
        let Some(line) = evidence.source(&hit.item) else {
            continue;
        };
        if !sessions.contains(&line.session) {
            if sessions.len() == query.limits.zoom_sessions {
                continue;
            }
            sessions.push(line.session.clone());
        }
        if !centers.contains(&line.source) {
            centers.push(line.source.clone());
        }
    }
    if centers.is_empty() {
        return vec![];
    }
    let around = query.limits.zoom_around;
    let Ok(lines) = view.lines(query.owner, &centers, around).await else {
        return vec![];
    };
    // A view can lag behind the seat. Never add a withdrawn turn. One that the
    // evidence already holds still fails the final check, so the host follows
    // the journal and asks again.
    let mut gone: BTreeSet<_> = (evidence.unfit.iter())
        .filter_map(|item| match item {
            Item::Said(line) => Some(line.clone()),
            Item::Claim(_) => None,
        })
        .collect();
    if let Some(seat) = query.seat {
        let refs: Vec<_> = lines.iter().map(|l| SourceRef::from(&l.source)).collect();
        let Ok(fallen) = seat.fallen(&refs).await else {
            return vec![];
        };
        gone.extend(fallen.iter().map(Ref::from));
    }
    let mut places = BTreeMap::<&str, Vec<&Said>>::new();
    for line in &lines {
        places.entry(&line.session).or_default().push(line);
    }
    for turns in places.values_mut() {
        turns.sort_by_key(|line| (line.place, &line.source));
    }
    let mut chosen = Vec::<Turn>::new();
    let found: Vec<_> = centers
        .iter()
        .filter_map(|center| {
            places.values().find_map(|turns| {
                let at = turns.iter().position(|line| &line.source == center)?;
                Some((center, turns, at))
            })
        })
        .collect();
    // The leading matches keep their whole scene: a reply or a correction can
    // come two turns later. Then every other match gets the turns right beside
    // it before any gets the next ones.
    let scenes = scenes(query).min(found.len());
    let near = (1..=around).flat_map(|n| (scenes..found.len()).map(move |i| (i, n)));
    let order = (0..scenes)
        .flat_map(|i| (1..=around).map(move |n| (i, n)))
        .chain(near);
    for (i, n) in order {
        let (center, turns, at) = &found[i];
        let itself = (n == 1).then_some(*at);
        let beside = [at.checked_add(n), at.checked_sub(n)];
        for place in itself.into_iter().chain(beside.into_iter().flatten()) {
            if let Some(line) = turns.get(place)
                && !gone.contains(&line.source)
                && !chosen.iter().any(|turn| turn.line == line.source)
            {
                chosen.push(Turn {
                    center: centers.contains(&line.source),
                    line: line.source.clone(),
                    of: (*center).clone(),
                });
            }
        }
    }
    let mut extra = Evidence::default();
    for line in lines {
        if chosen.iter().any(|turn| turn.line == line.source)
            && !evidence.ranges.contains_key(&line.source)
            && !evidence.superseded(&Item::Said(line.source.clone()))
            && query.covers(&line)
        {
            extra.lines.insert(line.source.clone(), line);
        }
    }
    if extra.exclude(query).is_err() {
        return vec![];
    }
    evidence.lines.append(&mut extra.lines);
    evidence.ranges.append(&mut extra.ranges);
    chosen.retain(|turn| evidence.lines.contains_key(&turn.line));
    chosen
}

/// How many leading matches are shown with all their turns. Those scenes take
/// about half of the space for context, and the best match always has its own.
fn scenes(query: &Query<'_>) -> usize {
    let limits = &query.limits;
    let scene = limits.zoom_around.saturating_mul(2 * limits.preview_chars);
    (limits.zoom_share(query.chars) / 2 / scene.max(1)).max(1)
}

impl Evidence {
    /// The original of a match, or the first one that its statement cites.
    fn source(&self, item: &Item) -> Option<&Said> {
        match item {
            Item::Said(line) => self.lines.get(line),
            Item::Claim(id) => {
                let cited = self.claims.get(id)?.claim.evidence.iter().map(|q| &q.line);
                cited
                    .chain(self.roots.get(id).into_iter().flatten())
                    .find_map(|line| self.lines.get(line))
            }
        }
    }
}
