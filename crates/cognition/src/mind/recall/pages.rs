// SPDX-License-Identifier: AGPL-3.0-only
//! A timeline competes for space only when several direct hits support it.
use super::{
    Evidence, Item, Query, Quote, Ranking, Status, View, evidence::page_support, record, sequence,
    window::told,
};
use crate::mind::{claim::Kind, page, ports::Kept, thought::Material};
use psys_outlets::outlets::SourceRef;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) struct Excerpt {
    pub value: Value,
    pub from: BTreeSet<SourceRef>,
    pub shown: BTreeSet<u64>,
    pub verbatim: Vec<Quote>,
}

fn relevance(
    row: &Kept,
    seeds: &[Item],
    question: &str,
    evidence: &Evidence,
) -> Option<(bool, usize)> {
    let name = row.claim.about.first()?;
    // A single ordinary word can occur incidentally even in several hits.
    // Require a phrase, a name, or an independently named speaker.
    let named = name.chars().any(char::is_uppercase)
        || !name.chars().any(char::is_lowercase)
        || name.split_whitespace().nth(1).is_some();
    let mut hits = 0;
    let mut speaker = false;
    for id in row.claim.derived_from.iter().filter_map(sequence) {
        if seeds.contains(&Item::Claim(id)) {
            hits += 1;
            let holder = &evidence.claims[&id].claim.holder;
            speaker |= !holder.eq_ignore_ascii_case(name)
                && !holder.is_empty()
                && question
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|s| s.eq_ignore_ascii_case(holder));
        }
    }
    // Prefer the specific account over a participant's entire biography.
    if hits == 0 || !(speaker || named && hits >= 2) {
        return None;
    }
    let lines = row.claim.text.lines().count();
    // A named witness is a second independent clue. Among short accounts
    // prefer the one covering more steps, even if the wording varies.
    if speaker && lines <= seeds.len() {
        return Some((!named, seeds.len() - lines));
    }
    Some((true, seeds.len() + lines.div_ceil(hits.min(12))))
}

pub(super) async fn select(
    view: &dyn View,
    query: &Query<'_>,
    ranking: &Ranking,
    evidence: &mut Evidence,
) -> Option<Excerpt> {
    if query.scope.within.is_some() || query.scope.edition.is_some() {
        return None;
    }
    // A bounded judge may complete a smaller prefix. Keep all paths'
    // votes unless every hit in the proposed head was actually scored.
    const HEAD: usize = 12;
    let depth = if ranking.judge == Some(Status::Complete)
        && ranking
            .hits
            .iter()
            .take(HEAD)
            .all(|hit| hit.judged.is_some())
    {
        HEAD
    } else {
        ranking.hits.len()
    };
    let seeds: Vec<_> = ranking
        .hits
        .iter()
        .take(depth)
        .filter(|hit| matches!(hit.item, Item::Claim(_)))
        .map(|hit| hit.item.clone())
        .collect();
    if seeds.len() < 2 {
        return None;
    }
    let mut pages = std::mem::take(&mut evidence.pages);
    // A page cites the claims, so a link search in the opposite direction
    // can find it even when neither its title nor its vector ranked highly.
    let links = view
        .by_links(
            query.owner,
            &seeds,
            &[],
            query.scope,
            query.per_path.max(12).saturating_add(seeds.len()),
        )
        .await;
    if let Ok(hits) = links {
        let ids: Vec<_> = hits
            .into_iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id)
                    if !evidence.claims.contains_key(&id) && !pages.iter().any(|k| k.seq == id) =>
                {
                    Some(id)
                }
                _ => None,
            })
            .collect();
        if !ids.is_empty()
            && let Ok(rows) = view
                .recallable_at(query.owner, &ids, query.scope.known_by)
                .await
        {
            pages.extend(rows.into_iter().filter(|k| k.claim.kind == Kind::Page));
        }
    }
    let (_, row) = page::find(query.question, &pages)
        .into_iter()
        .filter_map(|k| Some((relevance(k, &seeds, query.question, evidence)?, k)))
        .min_by_key(|(cost, k)| {
            (
                std::cmp::Reverse(k.claim.about[0].split_whitespace().count()),
                *cost,
            )
        })?;
    let history = page_support(view, query.owner, row, query.scope.known_by)
        .await
        .ok()?;
    let material = Material {
        holder: row.claim.holder.clone(),
        near: history.bases,
        said: history.lines,
        ..Material::default()
    };
    // The page as a whole must still stand, even if only a few lines fit.
    let mut dependencies = row.claim.rests_on();
    dependencies.extend(material.near.iter().flat_map(|k| k.claim.rests_on()));
    query.check(&dependencies).await.ok()?;
    // A step that the judge ruled out does not come back with the timeline. One
    // that also rests on a match stays.
    let fits = |index| {
        page::trace(&row.claim, index, &material).is_none_or(|support| {
            let claims = support.claims.iter().map(|k| Item::Claim(k.seq));
            let lines = support.lines.iter().map(|l| Item::Said(l.source.clone()));
            let items: Vec<_> = claims.chain(lines).collect();
            !items.iter().any(|item| evidence.unfit.contains(item))
                || ranking.hits.iter().any(|hit| items.contains(&hit.item))
        })
    };
    excerpt(row, &material, query, fits)
}

fn excerpt(
    row: &Kept,
    material: &Material,
    query: &Query<'_>,
    fits: impl Fn(usize) -> bool,
) -> Option<Excerpt> {
    if query.once && query.given.iter().any(|q| q.line == record(row.seq)) {
        return None;
    }
    let page = &row.claim;
    // Keep a short overview even in a large note. Extra space belongs to
    // direct evidence, not an ever longer sample of the same timeline.
    let limit = (query.chars / 2).min(2_048);
    let mut value = json!({"who":page.holder, "page":""});
    if page.fiction {
        value["fiction"] = json!(true);
    }
    let mut budget = limit.checked_sub(value.to_string().chars().count())?;
    let lines = loop {
        let mut lines = page::excerpt(page, budget);
        lines.retain(|(index, _)| fits(*index));
        if lines.len() < 2 {
            return None;
        }
        value["page"] = json!(
            lines
                .iter()
                .map(|(_, text)| *text)
                .collect::<Vec<_>>()
                .join("\n")
        );
        let cost = value.to_string().chars().count();
        if cost <= limit {
            break lines;
        }
        budget = budget.checked_sub(cost - limit)?;
    };
    let mut result = Excerpt {
        value,
        from: BTreeSet::from([SourceRef::from(&record(row.seq))]),
        shown: BTreeSet::new(),
        verbatim: query
            .once
            .then(|| told(row.seq, &page.text))
            .into_iter()
            .collect(),
    };
    for (index, text) in lines {
        let support = page::trace(page, index, material)?;
        for k in support.claims {
            result.from.insert((&record(k.seq)).into());
            if text.contains(&k.claim.text) && result.shown.insert(k.seq) && query.once {
                result.verbatim.push(told(k.seq, &k.claim.text));
            }
        }
        for line in support.lines {
            if query.given.iter().any(|q| q.line == line.source) {
                return None;
            }
            result.from.insert((&line.source).into());
            if !line.text.is_empty() && text.contains(&line.text) {
                let quote = Quote {
                    line: line.source.clone(),
                    start: 0,
                    end: line.text.len().try_into().ok()?,
                };
                if !result.verbatim.contains(&quote) {
                    result.verbatim.push(quote);
                }
            }
        }
    }
    Some(result)
}
