// SPDX-License-Identifier: AGPL-3.0-only
//! What may cross between real life and a fictional space. Everyday things do,
//! in both directions. Work details and sensitive information never enter the
//! space, and what happens there stays silent while the person works.
//!
//! A [`Happening`] keeps its mark as fiction and has no way into a contact, so
//! it can never become a reason to reach out first.
use psys_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
};
use psys_types::Note;

/// What the person is doing with this message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Casual,
    Work,
}

/// Something that happened in a fictional space, told as a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Happening(Note);

impl Happening {
    /// `note` already says that it is fiction, in the words of its space.
    pub fn fiction(note: Note) -> Self {
        Self(note)
    }

    /// Beside a casual message only.
    pub fn told(self, focus: Focus) -> Option<Note> {
        (focus == Focus::Casual).then_some(self.0)
    }
}

/// A space's own notes about its life, held back while the person works.
pub struct Offstage<P> {
    pub plug: P,
    /// The whole run is work, whatever the words of its message sound like.
    pub working: bool,
}

impl<P: Plug<Heard>> Plug<Heard> for Offstage<P> {
    fn name(&self) -> &str {
        self.plug.name()
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let focus = if self.working {
                Focus::Work
            } else {
                focus(&input.words)
            };
            // Ask nothing of the space for a message it may not enter.
            if focus == Focus::Work {
                return Ok(vec![]);
            }
            let notes = self.plug.at(input, cx).await?;
            let notes = notes.into_iter().map(Happening::fiction);
            Ok(notes.filter_map(|one| one.told(focus)).collect())
        })
    }
}

/// Things that work is about, in English and Korean.
const WORK: [&str; 52] = [
    "bug",
    "code",
    "commit",
    "compile",
    "database",
    "deadline",
    "debug",
    "deploy",
    "deployment",
    "endpoint",
    "function",
    "invoice",
    "merge",
    "migration",
    "project",
    "pull request",
    "refactor",
    "release",
    "repo",
    "repository",
    "server",
    "spreadsheet",
    "stack trace",
    "test suite",
    "unit test",
    "client",
    "customer",
    "contract",
    "budget",
    "코드",
    "커밋",
    "컴파일",
    "데이터베이스",
    "마감",
    "디버그",
    "디버깅",
    "배포",
    "함수",
    "송장",
    "마이그레이션",
    "프로젝트",
    "리팩터",
    "리팩토링",
    "릴리스",
    "저장소",
    "서버",
    "테스트",
    "버그",
    "고객사",
    "거래처",
    "계약서",
    "보고서",
];
/// Information that stays between the person and the agent.
const PRIVATE: [&str; 40] = [
    "password",
    "passcode",
    "api key",
    "secret",
    "token",
    "credential",
    "ssn",
    "passport",
    "credit card",
    "bank account",
    "salary",
    "debt",
    "diagnos",
    "medication",
    "therapy",
    "therapist",
    "pregnan",
    "disease",
    "lawsuit",
    "divorce",
    "비밀번호",
    "비번",
    "암호",
    "인증",
    "토큰",
    "주민등록",
    "여권",
    "카드번호",
    "계좌",
    "연봉",
    "월급",
    "빚",
    "대출",
    "진단",
    "복용",
    "우울증",
    "임신",
    "소송",
    "이혼",
    "비밀",
];

/// Whether the text has one of the words. `stems` also match longer words.
fn says(text: &str, words: &[&str], stems: bool) -> bool {
    let low = text.to_lowercase();
    words.iter().any(|word| {
        low.match_indices(word).any(|(at, _)| {
            // "Codec" is no code and "clientele" no client, but Korean joins
            // particles to a word.
            let end = &low[at + word.len()..];
            let plural = end.strip_prefix('s').unwrap_or(end);
            let start = low[..at].chars().next_back();
            !word.is_ascii()
                || (start.is_none_or(|c| !c.is_ascii_alphanumeric())
                    && (stems
                        || plural
                            .chars()
                            .next()
                            .is_none_or(|c| !c.is_ascii_alphanumeric())))
        })
    })
}

/// Code, a path, a command or an address of a program.
fn technical(text: &str) -> bool {
    text.contains("```")
        || text.contains("://")
        || text.split_whitespace().any(|word| {
            let word = word.trim_matches(|c: char| ",.;:!?()\"'`".contains(c));
            let file = word.rsplit_once('.').is_some_and(|(name, end)| {
                !name.is_empty()
                    && [
                        "rs", "py", "js", "ts", "tsx", "go", "java", "c", "h", "cpp", "md", "json",
                        "toml", "yaml", "yml", "sql", "sh", "html", "css", "csv", "xlsx", "pdf",
                        "docx", "log", "env",
                    ]
                    .contains(&end)
            });
            file || word.contains("::")
                || word.contains("()")
                || word.contains('@')
                || (word.contains('_') && word.chars().any(|c| c.is_ascii_alphabetic()))
                || (word.starts_with(['/', '~']) && word[1..].contains('/'))
        })
}

/// Whether this message is about work. Doubt keeps the space silent only where
/// something names work, so small talk stays small talk.
pub fn focus(words: &str) -> Focus {
    if technical(words) || says(words, &WORK, false) {
        Focus::Work
    } else {
        Focus::Casual
    }
}

/// Whether something from real life may enter a fictional space: an everyday
/// thing without work details or sensitive information.
pub fn everyday(text: &str) -> bool {
    // A long number is an account, a phone or an identity.
    let long = text
        .split(|c: char| !(c.is_ascii_digit() || c == '-'))
        .any(|run| run.chars().filter(char::is_ascii_digit).count() >= 7);
    !technical(text) && !long && !says(text, &WORK, false) && !says(text, &PRIVATE, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_things_enter_and_work_or_private_ones_do_not() {
        for text in [
            "Sam likes barley tea in the evening",
            "They had a hard day and slept badly",
            "산책을 좋아하고 고양이를 키운다",
            "Codecs of a clientele", // words that only contain a work word
        ] {
            assert!(everyday(text), "{text}");
        }
        for text in [
            "The deploy to the staging server failed",
            "They edit src/main.rs at night",
            "Their API key starts with sk",
            "010-1234-5678",
            "diagnosed last week",
            "계좌를 새로 만들었다",
            "프로젝트 마감이 금요일이다",
            "sam@example.com",
        ] {
            assert!(!everyday(text), "{text}");
        }
    }

    #[test]
    fn a_working_run_hears_nothing_of_a_space_whatever_its_words() {
        struct Rain;
        impl Plug<Heard> for Rain {
            fn name(&self) -> &str {
                "rain"
            }
            fn at<'a>(
                &'a self,
                _: &'a HeardIn,
                _: &'a Cx,
            ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
                let note = Note {
                    text: "[fiction] It rained in the village".into(),
                    from: vec![],
                    seen: psys_types::Seen::ModelOnly,
                };
                Box::pin(async { Ok(vec![note]) })
            }
        }
        let told = |working, words: &str| {
            let input = HeardIn {
                owner: psys_types::Owner::new("desk", "sam", "ada").unwrap(),
                session: "one".into(),
                words: words.into(),
            };
            let cx = Cx {
                now: psys_types::At(0),
                utc_offset_min: None,
                deadline: psys_types::At(u64::MAX),
                cancel: Default::default(),
            };
            let plug = Offstage {
                plug: Rain,
                working,
            };
            let notes = psys_outlets::seat_test::block(plug.at(&input, &cx));
            notes.unwrap().len()
        };
        for words in ["Plan the garden party", "오늘 일정 정리해 줘"] {
            assert_eq!((told(false, words), told(true, words)), (1, 0), "{words}");
        }
        assert_eq!(told(false, "Fix the bug in parser.rs"), 0);
    }

    #[test]
    fn a_working_message_is_no_small_talk() {
        assert_eq!(focus("How was your day?"), Focus::Casual);
        assert_eq!(focus("오늘 뭐 했어?"), Focus::Casual);
        assert_eq!(focus("Fix the bug in parser.rs"), Focus::Work);
        assert_eq!(focus("이 코드 왜 안 돌아가?"), Focus::Work);
        let note = Note {
            text: "[fiction] It rained in the village".into(),
            from: vec![],
            seen: psys_types::Seen::ModelOnly,
        };
        let told = Happening::fiction(note.clone()).told(Focus::Casual);
        assert_eq!(told, Some(note.clone()));
        assert_eq!(Happening::fiction(note).told(Focus::Work), None);
    }
}
