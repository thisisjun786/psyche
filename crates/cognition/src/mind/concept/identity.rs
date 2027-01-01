// SPDX-License-Identifier: AGPL-3.0-only
use super::{Claim, Kind};

pub(super) fn label(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars().any(char::is_alphabetic)
        && !s.contains([',', ';', ':', '，', '、', '。', '\n', '\r'])
}

fn name_shape(s: &str) -> bool {
    s.split_whitespace().all(|part| {
        part.chars()
            .find(|ch| ch.is_alphabetic())
            .is_some_and(|ch| !ch.is_lowercase())
    })
}

pub(super) fn names(a: &str, b: &str) -> bool {
    if !label(a) || !label(b) || a == b {
        return false;
    }
    let description = |short: &str, long: &str| {
        !name_shape(long)
            && long
                .split_whitespace()
                .any(|part| part.eq_ignore_ascii_case(short))
    };
    !description(a, b) && !description(b, a)
}

/// A shortened name or a one-character variant in a shared context.
/// Numbers are significant even for two otherwise identical labels.
pub(super) fn comparable(a: &str, b: &str) -> bool {
    if !name_shape(a)
        || !name_shape(b)
        || a.chars()
            .filter(|c| c.is_numeric())
            .ne(b.chars().filter(|c| c.is_numeric()))
    {
        return false;
    }
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    if a == b
        || a.split_whitespace().any(|word| word == b)
        || b.split_whitespace().any(|word| word == a)
    {
        return true;
    }
    let (a, b) = (a.chars().collect::<Vec<_>>(), b.chars().collect::<Vec<_>>());
    if a.len().min(b.len()) < 4 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    prefix + suffix + 1 >= a.len().max(b.len())
}

/// With no typed predicate, consider only a self-contained identification
/// frame. Lists, overlapping spans and predicates with arguments are not
/// evidence of a second name. The model still has to establish identity.
pub(super) fn assertion(claim: &Claim) -> bool {
    let [a, b] = claim.about.as_slice() else {
        return false;
    };
    if claim.kind != Kind::Fact || claim.relation.is_some() || !names(a, b) {
        return false;
    }
    identifies(&claim.text, a, b)
}

/// The two names of a sentence that says nothing but that they are names of
/// one thing. No model has to confirm it.
pub(super) fn stated(claim: &Claim) -> Option<(&str, &str)> {
    const SAYS: [&str; 5] = [
        "is also known as",
        "is another name for",
        "is an alias of",
        "is an alias for",
        "aka",
    ];
    if !assertion(claim) {
        return None;
    }
    let [a, b] = claim.about.as_slice() else {
        return None;
    };
    let text = claim.text.trim().trim_end_matches(['.', '!']);
    [(a, b), (b, a)].into_iter().find_map(|(first, last)| {
        let between = text.strip_prefix(&**first)?.strip_suffix(&**last)?;
        let between = between.strip_prefix(' ')?.strip_suffix(' ')?;
        SAYS.contains(&between).then_some((&**first, &**last))
    })
}

pub(super) fn identifies(text: &str, a: &str, b: &str) -> bool {
    // Scripts without case may attach a particle or verb directly to a name,
    // so only a cased letter or a digit shows that the name continues.
    let joined = |ch: char| ch.is_lowercase() || ch.is_uppercase() || ch.is_numeric();
    let text = text.trim().trim_end_matches(['.', '。', '!']);
    let (first, last) = if text.ends_with(a) { (b, a) } else { (a, b) };
    let Some(before_last) = text.strip_suffix(last) else {
        return false;
    };
    let Some((prefix, between)) = before_last.split_once(first) else {
        return false;
    };
    if prefix.contains(['.', ';', ':', '?', '!'])
        || matches!(between, "-" | "–")
        || prefix.contains(last)
        || prefix.ends_with(joined)
        || between.starts_with(joined)
        || between.ends_with(joined)
    {
        return false;
    }
    let gap = between.trim();
    if gap.contains([';', ':', '.', '?', '、', '，', '/', '&'])
        || (gap.contains(',') && !prefix.trim().ends_with(','))
    {
        return false;
    }
    let proper = name_shape(first) && name_shape(last);
    // A dash inside a word is spelling; one standing alone can equate names.
    let marked =
        gap.contains(['=', '—']) || gap.split_whitespace().any(|word| matches!(word, "-" | "–"));
    if !proper {
        // A role can introduce a name. Do not infer the reverse from a
        // trailing description without an explicit equivalence marker.
        return marked && (name_shape(first) || name_shape(last))
            || prefix.is_empty()
                && first.split_whitespace().count() == 2
                && name_shape(last)
                && !gap.is_empty()
                && gap
                    .chars()
                    .all(|ch| ch.is_alphabetic() || ch.is_whitespace());
    }
    let uncased = gap
        .chars()
        .filter(|ch| ch.is_alphabetic() && !ch.is_lowercase() && !ch.is_uppercase())
        .count();
    let apposition = prefix.trim().ends_with(',') && gap.starts_with(',');
    let link = gap.split_whitespace().count();
    marked
        || uncased >= 2
        || (prefix.is_empty() || apposition) && link >= 2
        || prefix.split_whitespace().count() >= 2 && link == 1 && !gap.contains(',')
}
