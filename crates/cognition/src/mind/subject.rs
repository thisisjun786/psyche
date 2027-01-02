// SPDX-License-Identifier: AGPL-3.0-only
//! Whether a sentence says something about the person it was heard from.
use super::{claim::Kind, korean::last_sound, ports::Kept};
use psys_outlets::Owner;

const PERSON: &[&str] = &["user", "person"];
const PERSON_KO: &[&str] = &["사용자", "유저", "이용자", "당신"];

/// What can follow "The user" as a verb. "The user interface was rebuilt" is
/// not about a person.
const VERBS: &[&str] = &[
    "are", "asks", "believes", "can", "chose", "could", "did", "does", "feels", "found", "gave",
    "had", "has", "have", "is", "keeps", "knew", "knows", "likes", "lives", "made", "may", "might",
    "must", "need", "needs", "prefer", "prefers", "said", "saw", "says", "should", "thinks",
    "thought", "told", "uses", "want", "wants", "was", "were", "will", "works", "would", "wrote",
];

/// Words that only place a sentence in time or in a conversation.
const OPENINGS: &[&str] = &[
    "after",
    "as",
    "at",
    "before",
    "during",
    "earlier",
    "in",
    "later",
    "on",
    "since",
    "then",
    "today",
    "when",
    "while",
    "yesterday",
];
const OPENINGS_KO: &[&str] = &[
    "오늘", "어제", "그제", "당시", "이번", "이후", "현재", "최근",
];

/// Endings of a Korean verb that describes the noun after it. In "사용자가
/// 요청한 배포를 마쳤다" the person is not who finished.
const DESCRIBING: &[&str] = &[
    "한",
    "된",
    "던",
    "할",
    "하는",
    "원하는",
    "쓰는",
    "보는",
    "있는",
    "없는",
    "켜는",
    "누른",
    "올린",
    "보낸",
    "준",
    "고른",
    "남긴",
    "만든",
    "적은",
    "물은",
    "쓸",
    "볼",
    "켤",
    "끌",
    "누를",
    "고를",
];
const NOT_DESCRIBING: &[&str] = &[
    "또한", "대한", "위한", "관한", "통한", "제한", "권한", "역할", "분할", "수준", "기준", "표준",
];

/// A Korean word with the particle of a subject or a topic, without it.
/// Returns whether the particle can also belong to a clause inside the sentence.
pub(super) fn korean(word: &str) -> Option<(&str, bool)> {
    for particle in ["께서는", "께서", "은", "는", "이", "가"] {
        let Some(stem) = word.strip_suffix(particle) else {
            continue;
        };
        let closed = stem.chars().next_back().and_then(last_sound);
        let fits = match particle {
            "은" | "이" => closed.is_some_and(|sound| sound != 0),
            "는" | "가" => closed.is_none_or(|sound| sound == 0),
            _ => true,
        };
        if fits && !stem.is_empty() {
            return Some((stem, matches!(particle, "이" | "가" | "께서")));
        }
    }
    None
}

/// Whether a subject right before these words belongs to a clause that only
/// describes a noun.
pub(super) fn describes(rest: &[impl AsRef<str>]) -> bool {
    rest.iter().take(3).map(AsRef::as_ref).any(|word| {
        DESCRIBING.iter().any(|end| word.ends_with(end))
            && !NOT_DESCRIBING.iter().any(|end| word.ends_with(end))
    })
}

fn bare(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Whether the sentence has the person as its subject, under a general word or
/// one of `names`. Only the opening counts: "a switch that the user can turn
/// on" is about the switch.
pub(super) fn person<'a>(text: &str, names: impl Iterator<Item = &'a str>) -> bool {
    let names: Vec<_> = names.filter(|name| !name.trim().is_empty()).collect();
    let about = |part: &str| {
        let tokens: Vec<_> = part.split_whitespace().map(bare).collect();
        english(&tokens, &names) || spoken_of(&tokens, &names)
    };
    let opening = text.split_whitespace().next().map(bare).unwrap_or_default();
    let opens = OPENINGS.contains(&opening.to_lowercase().as_str());
    about(text) || opens && text.split_once(", ").is_some_and(|(_, main)| about(main))
}

fn english(tokens: &[&str], names: &[&str]) -> bool {
    let verb = |rest: &[&str]| {
        let mut rest = rest.iter().map(|word| word.to_lowercase());
        rest.find(|word| !word.ends_with("ly") && !["also", "now", "then"].contains(&&**word))
            .is_some_and(|word| VERBS.contains(&word.as_str()) || word.ends_with("ed"))
    };
    let lower = |at: usize| tokens.get(at).map(|word| word.to_lowercase());
    let first = usize::from(lower(0).as_deref() == Some("the"));
    if let Some(word) = lower(first)
        && (PERSON.contains(&word.as_str()) || word == "you")
    {
        return verb(&tokens[first + 1..]);
    }
    names.iter().any(|name| {
        let name: Vec<_> = name.split_whitespace().collect();
        tokens.starts_with(&name) && verb(&tokens[name.len()..])
    })
}

fn spoken_of(tokens: &[&str], names: &[&str]) -> bool {
    let skipped = tokens
        .iter()
        .take(4)
        .take_while(|word| {
            korean(word).is_none()
                && (word.contains(|c: char| c.is_ascii_digit())
                    || word.ends_with('에')
                    || word.ends_with("에서")
                    || OPENINGS_KO.contains(word))
        })
        .count();
    let Some((subject, within)) = tokens.get(skipped).and_then(|word| korean(word)) else {
        return false;
    };
    let plain = subject
        .strip_suffix('님')
        .or_else(|| subject.strip_suffix('씨'))
        .unwrap_or(subject);
    let known = |list: &[&str]| list.contains(&subject) || list.contains(&plain);
    (known(PERSON_KO) || known(names)) && !(within && describes(&tokens[skipped + 1..]))
}

impl Kept {
    /// Whether an earlier version drew a statement about the person from the
    /// agent's own words. The holder is always the speaker of the cited line.
    pub(super) fn misattributed(&self, owner: &Owner, names: [&str; 3]) -> bool {
        let claim = &self.claim;
        // An impression is the agent's own view of the person, and may be.
        !matches!(claim.kind, Kind::Reading | Kind::Page)
            && claim.derived_from.is_empty()
            && !claim.evidence.is_empty()
            && claim.holder == owner.agent()
            && !claim.other
            && owner.agent() != owner.person()
            && person(
                &claim.text,
                names.into_iter().filter(|name| *name != owner.agent()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::person;

    #[test]
    fn only_a_sentence_about_the_person_has_them_as_its_subject() {
        for text in [
            "사용자는 UI가 없다고 설명했다.",
            "사용자가 회상 상태를 보고했다.",
            "2026-12-31에 사용자는 규칙을 물었다.",
            "사용자가 보안에 대한 설명을 했다.",
            "준님은 짧은 답을 원한다.",
            "The user explained that there is no UI.",
            "The person prefers short answers.",
            "User said the recall works.",
            "On 2026-12-31, the user reported a fault.",
            "Zev Hart prefers tea.",
            "You said that it works.",
        ] {
            assert!(person(text, ["Zev Hart", "준"].into_iter()), "{text}");
        }
        for text in [
            "사용자가 요청한 배포를 완료했다.",
            "설정에 사용자가 켜는 스위치를 추가했다.",
            "버튼을 추가해 사용자가 직접 고르게 했다.",
            "사용자 설정을 옮겼다.",
            "The user interface was rebuilt.",
            "The user settings were moved.",
            "User-facing text was fixed.",
            "The assistant told the user about the port.",
            "After the user approved, the assistant deployed it.",
            "Zev Hartmann prefers tea.",
        ] {
            assert!(!person(text, ["Zev Hart", "준"].into_iter()), "{text}");
        }
    }
}
