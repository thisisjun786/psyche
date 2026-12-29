// SPDX-License-Identifier: AGPL-3.0-only
//! "What happened next?" is answered beside an event, by words that share
//! nothing with it. Find where the last observed event was told and keep room
//! for the turns that follow it in the same conversation.
use super::{Query, chain::Link, wording};
use crate::mind::ports::{Item, View};
use psyche_outlets::commit::Unsure;

/// Places where the event may have been told, best first.
const ANCHORS: usize = 2;
/// Turns after each of them.
const AFTER: usize = 2;

pub(super) async fn find(view: &dyn View, q: &Query<'_>) -> Result<Vec<Link>, Unsure> {
    let Some(event) = observed(q.question) else {
        return Ok(vec![]);
    };
    let terms = wording::terms(&event);
    let hits = view.by_words(q.owner, &terms, q.scope, ANCHORS * 4).await?;
    let ids: Vec<_> = hits
        .iter()
        .filter_map(|hit| match hit.item {
            Item::Claim(id) => Some(id),
            Item::Said(_) => None,
        })
        .collect();
    let rows = if ids.is_empty() {
        vec![]
    } else {
        view.recallable_at(q.owner, &ids, q.scope.known_by).await?
    };
    let mut anchors = Vec::new();
    for hit in hits {
        let line = match hit.item {
            Item::Said(line) => Some(line),
            Item::Claim(id) => rows
                .iter()
                .find(|row| row.seq == id && !row.claim.fiction)
                .and_then(|row| row.claim.evidence.last())
                .map(|quote| quote.line.clone()),
        };
        if let Some(line) = line
            && !anchors.contains(&line)
            && anchors.len() < ANCHORS
        {
            anchors.push(line);
        }
    }
    if anchors.is_empty() {
        return Ok(vec![]);
    }
    let mut lines = view.lines(q.owner, &anchors, AFTER).await?;
    lines.sort_by(|a, b| (&a.session, a.place).cmp(&(&b.session, b.place)));
    let mut found = Vec::<Link>::new();
    for anchor in &anchors {
        let Some(at) = lines.iter().position(|line| &line.source == anchor) else {
            continue;
        };
        for line in lines[at..]
            .iter()
            .take(AFTER + 1)
            .take_while(|line| line.session == lines[at].session)
            .filter(|line| q.covers(line))
        {
            let item = Item::Said(line.source.clone());
            if !found.iter().any(|link| link.item == item) {
                found.push(Link {
                    item,
                    text: String::new(),
                });
            }
        }
    }
    Ok(found)
}

/// The last event the question takes as known, if it asks what came after.
fn observed(question: &str) -> Option<String> {
    let lower = question.to_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let happens = has(&[
        "did", "do", "does", "event", "events", "happen", "happened", "happens", "scene",
    ]);
    let next = happens && has(&["next", "subsequent", "then"])
        || ["다음에", "그 다음", "직후", "이어서"]
            .iter()
            .any(|w| lower.contains(w));
    if next && let Some(event) = listed(question) {
        return Some(event);
    }
    // "What did Ana do after she sold the boat?"
    let asks = happens && has(&["what", "which"]);
    let clause = |mark: &str| {
        let at = question.to_ascii_lowercase().find(mark)?;
        let start = at + mark.len();
        // An event has a subject and a verb. "After dinner" is only a time.
        let rest = question[start..].trim();
        let end = rest
            .find(['?', ',', '\n', '\u{ff1f}'])
            .unwrap_or(rest.len());
        let event = rest[..end].trim();
        (event.split_whitespace().count() > 2).then(|| event.to_owned())
    };
    if asks && let Some(event) = clause("after ") {
        return Some(event);
    }
    None
}

/// The last item of the list of things that already happened. Another list can
/// offer possible answers, before it or after it.
fn listed(question: &str) -> Option<String> {
    fn item(line: &str) -> Option<&str> {
        let line = line.trim();
        let rest = line.strip_prefix(['-', '*', '•']).or_else(|| {
            line.trim_start_matches(|c: char| c.is_ascii_digit())
                .strip_prefix(['.', ')'])
        })?;
        // "3.5 km" is no list item.
        rest.starts_with(char::is_whitespace)
            .then(|| rest.trim())
            .filter(|text| !text.is_empty())
    }
    // Each list with the line above it.
    let mut lists = Vec::<(&str, &str)>::new();
    let mut heading = Some("");
    for line in question.lines().filter(|line| !line.trim().is_empty()) {
        match (item(line), heading.take()) {
            (Some(text), Some(above)) => lists.push((above, text)),
            (Some(text), None) => {
                if let Some(list) = lists.last_mut() {
                    list.1 = text;
                }
            }
            (None, _) => heading = Some(line),
        }
    }
    let rank = |heading: &str| {
        let heading = heading.to_lowercase();
        let words = wording::words(&heading);
        let has = |list: &[&str]| list.iter().any(|w| words.contains(*w));
        if has(&["already", "earlier", "previous", "previously"])
            || ["so far", "지금까지", "이미"]
                .iter()
                .any(|w| heading.contains(w))
        {
            Some(0)
        } else if has(&[
            "answers",
            "candidates",
            "choice",
            "choices",
            "next",
            "option",
            "options",
            "possible",
            "subsequent",
            "what",
            "which",
        ]) || ["다음", "보기", "선택지", "후보"]
            .iter()
            .any(|w| heading.contains(w))
        {
            None
        } else {
            Some(1)
        }
    };
    lists
        .into_iter()
        .filter_map(|(heading, last)| Some((rank(heading)?, last)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, last)| last.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_question_about_what_came_next_names_an_observed_event() {
        for (question, event) in [
            (
                "So far:\n1. Ana sold the boat.\n2. Ben left town.\n\nWhat happens next?\n- Ana moves\n- Ben returns",
                Some("Ben left town."),
            ),
            (
                "What did Ana do after she sold the boat?",
                Some("she sold the boat"),
            ),
            (
                "What happened after the storm broke, and where?",
                Some("the storm broke"),
            ),
            (
                "지금까지:\n- 배를 팔았다\n- 벤이 떠났다\n그 다음에 무슨 일이 있었어?",
                Some("벤이 떠났다"),
            ),
            (
                "Possible answers:\n- Ana moves\n- Ben returns\n\nSo far:\n1. Ana sold the boat.\n2. Ben left town.\nWhat happens next?",
                Some("Ben left town."),
            ),
            (
                "Which of these happened next?\n- Ana moves\n- Ben returns",
                None,
            ),
            ("What did we eat after dinner?", None),
            ("What is on my list?\n- milk\n- tea", None),
            ("When is the next train?", None),
            ("Who looks after the old lighthouse?", None),
        ] {
            assert_eq!(observed(question).as_deref(), event, "{question}");
        }
    }
}
