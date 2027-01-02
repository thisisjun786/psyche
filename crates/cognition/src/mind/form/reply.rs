// SPDX-License-Identifier: AGPL-3.0-only
//! What the agent's own words may support. The prompt asks for the same, but a
//! small model still turns an explanation into something the person said, or
//! keeps it as a fact. Nothing is lost here: every original stays searchable.
use super::{Chunk, Reason};
use crate::mind::{claim::Kind, korean::last_sound, subject};

/// The agent, as a statement about it may begin.
const AGENT: &[&str] = &["assistant", "agent", "ai", "i", "we"];
const AGENT_KO: &[&str] = &[
    "어시스턴트",
    "에이전트",
    "비서",
    "나",
    "저",
    "내",
    "제",
    "ai",
];

/// Verbs of saying. They tell about a reply, not about work.
const REPORTS: &[&str] = &[
    "advised",
    "answered",
    "asked",
    "clarified",
    "described",
    "explained",
    "greeted",
    "informed",
    "listed",
    "mentioned",
    "noted",
    "offered",
    "outlined",
    "presented",
    "proposed",
    "recalled",
    "recommended",
    "replied",
    "reported",
    "responded",
    "said",
    "showed",
    "stated",
    "suggested",
    "summarized",
    "told",
    "warned",
];
/// Verbs of looking. What came of it is worth keeping if a tool really ran.
const LOOKS: &[&str] = &["checked", "confirmed", "observed", "verified"];
const LOOKS_KO: &[&str] = &["확인", "점검"];
/// Words that name a cause. After a look into files that is a finding, and
/// anything else said then may be a general explanation.
const CAUSES: &[&str] = &["because", "cause", "caused", "causes", "due"];
const CAUSES_KO: &[&str] = &["원인", "때문", "탓에", "탓이"];
/// Verbs that tell of a remark only with the word after them.
const REMARKS: &[(&str, &str)] = &[("added", "that"), ("pointed", "out")];
const REPORTS_KO: &[&str] = &[
    "설명", "안내", "보고", "말했", "말함", "답변", "답했", "대답", "언급", "제안", "추천", "권장",
    "주장", "알렸", "알려", "밝혔", "소개", "요약", "제시", "덧붙", "강조", "전했", "회상", "조회",
    "물었", "인사",
];
/// What follows a verb of saying that was written as a noun: "설명을 했다".
const LIGHT_KO: &[&str] = &["했다", "하였다", "함", "드렸다", "주었다", "줬다"];

/// Past forms that do not end in "ed".
const DONE: &[&str] = &[
    "became", "began", "bought", "broke", "brought", "built", "chose", "cut", "did", "drew",
    "found", "gave", "got", "kept", "left", "made", "paid", "put", "ran", "rebuilt", "sent", "set",
    "split", "took", "won", "wrote",
];
const PROMISES: &[&str] = &[
    "agreed",
    "agrees",
    "committed",
    "commits",
    "intends",
    "plans",
    "promised",
    "promises",
    "shall",
    "will",
    "won't",
];
/// The same after a form of "to be": "is going to send it".
const PROMISING: &[&str] = &["committed", "going", "planning"];
const PROMISES_KO: &[&str] = &[
    "약속했",
    "약속함",
    "겠다고",
    "기로 했",
    "기로 함",
    "기로 합의",
    "하겠습니다",
    "드리겠습니다",
    "두겠습니다",
    "놓겠습니다",
    "할게",
];

/// How somebody takes up an offer or confirms what was just said.
const ACCEPTS: &[&str] = &[
    "accepted",
    "agreed",
    "approved",
    "confirmed",
    "lgtm",
    "ok",
    "okay",
    "sure",
    "yeah",
    "yep",
    "yes",
    "네",
    "넵",
    "예",
    "응",
    "웅",
    "ㅇㅇ",
    "ㅇㅋ",
    "ㄱㄱ",
    "그래",
    "좋아",
    "좋아요",
    "좋습니다",
    "좋네",
    "맞아",
    "맞아요",
    "맞습니다",
    "오케이",
    "승인",
    "동의",
    "진행해",
    "진행해줘",
    "진행하자",
    "진행",
    "그렇게",
    "그러자",
    "하자",
    "해줘",
    "고고",
];
/// These accept only on their own. "Right now it fails" does not.
const ALONE: &[&str] = &["correct", "exactly", "right"];
/// "그렇게 하지 마" opens like a yes.
const REFUSES: &[&str] = &[
    "don't",
    "no",
    "not",
    "never",
    "마",
    "말고",
    "말자",
    "마라",
    "마세요",
    "말아줘",
    "아니",
    "아니야",
];
const ACCEPT_PHRASES: &[&str] = &["do it", "do that", "go ahead", "go for it", "sounds good"];

fn words(text: &str) -> Vec<String> {
    text.replace('\u{2019}', "'")
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether a reply of the person takes up what stands right before it. A
/// question does not, even when it opens with "yes".
fn accepts(text: &str) -> bool {
    let end = text
        .find(['.', '!', '?', '\n', '\u{ff1f}', '\u{3002}'])
        .unwrap_or(text.len());
    if text[end..].starts_with(['?', '\u{ff1f}']) {
        return false;
    }
    let said = words(&text[..end]);
    let has = |list: &[&str]| said.iter().any(|word| list.contains(&word.as_str()));
    if has(REFUSES) {
        return false;
    }
    let opening = said.iter().take(3).cloned().collect::<Vec<_>>().join(" ");
    let clause = words(text[..end].split(',').next().unwrap_or_default());
    let alone = matches!(clause.as_slice(), [word] if ALONE.contains(&word.as_str()));
    alone
        || said
            .first()
            .is_some_and(|word| ACCEPTS.contains(&word.as_str()))
        || ACCEPT_PHRASES.iter().any(|p| opening.starts_with(p))
}

/// Whether a sentence names the cause of something.
fn explains(text: &str) -> bool {
    CAUSES_KO.iter().any(|cause| text.contains(cause))
        || words(text).iter().any(|w| CAUSES.contains(&w.as_str()))
}

/// What a sentence says that the agent did, as far as its words tell.
#[derive(Debug, PartialEq, Eq)]
enum Act {
    Promised,
    Done,
    /// It only said something.
    Reported,
    /// It looked into something, which is work only if a tool ran.
    Looked,
    Unknown,
}

/// Whether a Korean verb ends in the past tense. "하고 있다" is a state and
/// "하겠다" is still to come.
fn past(word: &str) -> bool {
    let Some(stem) = word.strip_suffix('다') else {
        return false;
    };
    stem.chars()
        .next_back()
        .is_some_and(|c| last_sound(c) == Some(20) && !['있', '겠'].contains(&c))
        && !["있었", "없었"].iter().any(|state| stem.ends_with(state))
}

/// Whether the words after the subject announce an act: "is also going to send".
/// "is going well" and "is planning the trip" tell of a state.
fn promising(subject: &str, rest: &[String]) -> bool {
    let short = ["'m", "'s", "'re"].iter().any(|be| subject.ends_with(be));
    let filler = |word: &&String| {
        word.ends_with("ly") || ["also", "not", "now", "still"].contains(&word.as_str())
    };
    let mut rest = rest.iter().skip_while(filler);
    if !short
        && !rest
            .next()
            .is_some_and(|be| ["am", "is", "are"].contains(&be.as_str()))
    {
        return false;
    }
    let mut rest = rest.skip_while(filler);
    let verb = rest.next().map(String::as_str);
    let to = rest.next().map(String::as_str) == Some("to");
    to && verb.is_some_and(|verb| PROMISING.contains(&verb))
}

fn act(text: &str, agent: &str) -> Act {
    let words = words(text);
    let agent = agent.to_lowercase();
    if PROMISES_KO.iter().any(|promise| text.contains(promise)) {
        return Act::Promised;
    }
    let first = usize::from(words.first().is_some_and(|word| word == "the"));
    if let Some(subject) = words.get(first) {
        let bare = subject.split('\'').next().unwrap_or(subject);
        if AGENT.contains(&bare) || bare == agent {
            let rest = &words[first + 1..];
            if subject.ends_with("'ll") {
                return Act::Promised;
            }
            if promising(subject, rest) {
                return Act::Promised;
            }
            let at = rest.iter().position(|word| {
                !word.ends_with("ly")
                    && !["also", "already", "has", "have", "had", "just", "then"]
                        .contains(&word.as_str())
            });
            if let Some(at) = at {
                let verb = rest[at].as_str();
                let next = rest.get(at + 1).map(String::as_str);
                if PROMISES.contains(&verb) {
                    return Act::Promised;
                }
                let remark = |(said, after): &(&str, &str)| *said == verb && Some(*after) == next;
                if REPORTS.contains(&verb) || REMARKS.iter().any(remark) {
                    return Act::Reported;
                }
                if LOOKS.contains(&verb) {
                    return Act::Looked;
                }
                if verb.ends_with("ed") || DONE.contains(&verb) {
                    return Act::Done;
                }
            }
        }
    }
    let Some(last) = words.last() else {
        return Act::Unknown;
    };
    let before = words.len().checked_sub(2).map(|at| words[at].as_str());
    let names = |stems: &[&str]| {
        let has = |word: &str| stems.iter().any(|stem| word.contains(stem));
        has(last) || LIGHT_KO.contains(&last.as_str()) && before.is_some_and(has)
    };
    if names(REPORTS_KO) {
        return Act::Reported;
    }
    if names(LOOKS_KO) {
        return Act::Looked;
    }
    // "로그인 오류를 고쳤다". With another subject it is a state, not an act.
    let will = last.ends_with("겠다") && !last.ends_with("되겠다");
    let past = last.ends_with('함') || last.ends_with("완료") || past(last);
    let named = subject::korean(&words[0])
        .is_some_and(|(name, _)| AGENT_KO.contains(&name) || name == agent);
    let other = (0..words.len() - 1).any(|at| {
        subject::korean(&words[at])
            .is_some_and(|(_, within)| !(within && subject::describes(&words[at + 1..])))
    });
    let object = words.iter().any(|word| word.ends_with(['을', '를']));
    if will && (named || !other) {
        Act::Promised
    } else if past && (named || object && !other) {
        Act::Done
    } else {
        Act::Unknown
    }
}

impl Chunk<'_> {
    /// Refuse a statement that the agent's line `i` cannot support on its own:
    /// one about the person, and a general explanation or report. Kept are work
    /// it did, promises and what the person then accepted.
    pub(super) fn warranted(&self, i: usize, kind: Kind, text: &str) -> Result<(), Reason> {
        let line = &self.lines[i];
        let agent = self.lens.agent();
        if line.person || agent.is_empty() || line.speaker != agent {
            return Ok(());
        }
        let here = |line: &&crate::mind::ports::Said| line.session == self.lines[i].session;
        let people = self.lines.iter().filter(here).filter(|line| line.person);
        if subject::person(text, people.map(|line| line.speaker.as_str())) {
            return Err(Reason::PersonFromReply);
        }
        if self.fiction || !matches!(kind, Kind::Fact | Kind::Hearsay | Kind::Event) {
            return Ok(());
        }
        let answer = self.lines[i + 1..]
            .iter()
            .take_while(here)
            .find(|line| line.person);
        if answer.is_some_and(|line| accepts(&line.text)) {
            return Ok(());
        }
        let before = || {
            let lines = self.lines[..i].iter().rev();
            lines.take_while(here).take_while(|line| !line.person)
        };
        let worked = || before().any(|line| line.action() && !line.lookup());
        let inspected = || before().any(crate::mind::ports::Said::inspection);
        let act = act(text, agent);
        let stands = match act {
            Act::Promised | Act::Done => true,
            Act::Reported => false,
            // What somebody else reported is no result of the agent's work.
            _ if kind == Kind::Hearsay => false,
            Act::Looked => worked() || inspected(),
            Act::Unknown => worked() || explains(text) && inspected(),
        };
        if stands {
            Ok(())
        } else {
            Err(Reason::GeneralReply)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_and_promises_differ_from_explanations_and_reports() {
        for (text, expected) in [
            ("Vexa fixed the login bug.", Act::Done),
            ("The assistant added a retry handler.", Act::Done),
            ("The assistant added that it is slow.", Act::Reported),
            (
                "The assistant confirmed that the build passes.",
                Act::Looked,
            ),
            ("재시도 처리를 추가했다.", Act::Done),
            ("빌드가 통과하는 것을 확인했다.", Act::Looked),
            ("The assistant has already sent the invoice.", Act::Done),
            ("I'll send the list tomorrow.", Act::Promised),
            (
                "The assistant will check the logs on Friday.",
                Act::Promised,
            ),
            (
                "The assistant is going to send the report tomorrow.",
                Act::Promised,
            ),
            ("I'm also going to send the list.", Act::Promised),
            ("I\u{2019}ll send the list.", Act::Promised),
            ("Vexa is not going to delete the logs.", Act::Promised),
            (
                "The assistant is planning to split the file.",
                Act::Promised,
            ),
            ("The assistant won't touch the logs.", Act::Promised),
            ("The assistant is going well.", Act::Unknown),
            ("The report is going to be late.", Act::Unknown),
            (
                "The assistant explained that there is no UI.",
                Act::Reported,
            ),
            ("There is no UI for this.", Act::Unknown),
            ("로그인 오류를 수정했다.", Act::Done),
            ("어시스턴트는 예약을 취소했다.", Act::Done),
            (
                "어시스턴트가 내일까지 목록을 보내겠다고 했다.",
                Act::Promised,
            ),
            ("어시스턴트는 UI가 없다고 설명했다.", Act::Reported),
            ("회상 상태를 보고했다.", Act::Reported),
            ("기억을 정리하고 있다.", Act::Unknown),
            ("설정을 바꾸겠다.", Act::Promised),
            ("회상이 정상으로 동작했다.", Act::Unknown),
            ("라케시스는 행동 규칙을 맡는다.", Act::Unknown),
        ] {
            assert_eq!(act(text, "Vexa"), expected, "{text}");
        }
    }

    #[test]
    fn only_a_plain_yes_takes_up_an_offer() {
        for text in [
            "응 그렇게 해줘",
            "네, 진행해 주세요.",
            "Yes.",
            "Right.",
            "Correct, go on",
            "Go ahead with B",
        ] {
            assert!(accepts(text), "{text}");
        }
        for text in ["그래?", "어디 있어", "No.", "그건 아니야", "What about B?"] {
            assert!(!accepts(text), "{text}");
        }
    }
}
