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

/// What is running, as the core assembled it. It decides before any word is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// A declared piece of work, like one command to carry out. Nothing in it is small talk.
    Work,
    /// A conversation with an agent whose product gives it work.
    Worker,
    /// A conversation with an agent to talk with. People tell it about their jobs too, so
    /// only an actual task makes a message work.
    Companion,
}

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
    pub context: Context,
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
            let focus = focus(self.context, &input.words);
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

/// Words of someone at a computer task, in English and Korean.
const TASK: [&str; 28] = [
    "bug",
    "code",
    "commit",
    "compile",
    "database",
    "debug",
    "deploy",
    "deployment",
    "endpoint",
    "migration",
    "pull request",
    "refactor",
    "repo",
    "repository",
    "stack trace",
    "test suite",
    "unit test",
    "코드",
    "커밋",
    "컴파일",
    "데이터베이스",
    "디버그",
    "디버깅",
    "배포",
    "마이그레이션",
    "리팩터",
    "리팩토링",
    "버그",
];
/// Words that a job has and a talk about one's day has as well.
const JOB: [&str; 24] = [
    "client",
    "customer",
    "contract",
    "budget",
    "deadline",
    "invoice",
    "project",
    "spreadsheet",
    "release",
    "merge",
    "function",
    "server",
    "마감",
    "송장",
    "프로젝트",
    "고객사",
    "거래처",
    "계약서",
    "보고서",
    "테스트",
    "서버",
    "릴리스",
    "함수",
    "저장소",
];
/// Papers that only work asks for. Asking for one is a task for any agent.
const PAPERS: [&str; 22] = [
    "price quote",
    "quote for",
    "quotation for",
    "invoice",
    "meeting minutes",
    "minutes of the",
    "the minutes",
    "purchase order",
    "press release",
    "slide deck",
    "slides for",
    "status update",
    "견적",
    "송장",
    "공문",
    "회의록",
    "세금계산서",
    "발주서",
    "명세서",
    "품의서",
    "사업계획서",
    "보도자료",
];
/// Papers for work, unless the same words say that one is for home or school.
const DOCUMENTS: [&str; 14] = [
    "contract",
    "proposal",
    "report",
    "memo",
    "agenda",
    "presentation",
    "cover letter",
    "계약서",
    "보고서",
    "제안서",
    "기획서",
    "발표 자료",
    "발표자료",
    "이력서",
];
/// What sounds like one of them and is none.
const HOMELY: [&str; 6] = [
    "weather report",
    "report card",
    "book report",
    "school report",
    "lab report",
    "marriage proposal",
];
/// Whom or what a paper is for when it is no work.
const HOME: [&str; 40] = [
    "mom",
    "mum",
    "mother",
    "dad",
    "father",
    "son",
    "daughter",
    "kid",
    "child",
    "sister",
    "brother",
    "grandma",
    "grandmother",
    "grandpa",
    "grandfather",
    "wife",
    "husband",
    "friend",
    "school",
    "homework",
    "엄마",
    "아빠",
    "어머니",
    "아버지",
    "할머니",
    "할아버지",
    "동생",
    "언니",
    "오빠",
    "누나",
    "아들",
    "딸아이",
    "딸에게",
    "딸한테",
    "딸 숙제",
    "아내",
    "남편",
    "친구",
    "학교",
    "숙제",
];
/// People one writes to for work.
const PARTNERS: [&str; 18] = [
    "client",
    "customer",
    "vendor",
    "supplier",
    "investor",
    "stakeholder",
    "procurement",
    "고객",
    "거래처",
    "협력사",
    "협력업체",
    "납품처",
    "클라이언트",
    "투자자",
    "담당자",
    "본사",
    "팀장",
    "부장",
];
/// What one asks for to get something written, as an English verb.
const MAKING: [&str; 17] = [
    "write",
    "draft",
    "prepare",
    "review",
    "revise",
    "edit",
    "proofread",
    "summarize",
    "summarise",
    "translate",
    "create",
    "make",
    "compose",
    "format",
    "finish",
    "update",
    "send",
];
/// The same as the beginning of a Korean one.
const MAKING_KO: [&str; 15] = [
    "작성", "초안", "써", "만들", "정리", "검토", "수정", "고쳐", "번역", "요약", "준비", "보내",
    "다듬", "교정", "뽑아",
];
/// Health, law, staff and money matters. They stay out of a fictional space.
const MATTERS: [&str; 126] = [
    "surgery",
    "hospital",
    "clinic",
    "cancer",
    "tumor",
    "tumour",
    "biopsy",
    "illness",
    "medicine",
    "medical",
    "symptom",
    "prescription",
    "diabetes",
    "insulin",
    "miscarriage",
    "abortion",
    "overdose",
    "addiction",
    "lawyer",
    "attorney",
    "legal",
    "sued",
    "suing",
    "court case",
    "court date",
    "in court",
    "to court",
    "custody",
    "arrested",
    "bankrupt",
    "bankruptcy",
    "got fired",
    "was fired",
    "were fired",
    "be fired",
    "been fired",
    "getting fired",
    "fired from",
    "fired by",
    "laid off",
    "layoff",
    "dismissed",
    "dismissal",
    "resigned",
    "resignation",
    "severance",
    "harassment",
    "promotion",
    "demoted",
    "performance review",
    "job interview",
    "hr",
    "loan",
    "mortgage",
    "tax",
    "taxes",
    "income",
    "wage",
    "paycheck",
    "payroll",
    "병원",
    "수술",
    "입원",
    "퇴원",
    "투병",
    "항암",
    "암에 걸",
    "유방암",
    "위암",
    "폐암",
    "간암",
    "대장암",
    "췌장암",
    "혈액암",
    "정신과",
    "심리 상담",
    "공황",
    "불안장애",
    "처방",
    "증상",
    "혈압",
    "당뇨",
    "질환",
    "질병",
    "환자",
    "검진",
    "약을 먹",
    "약 먹",
    "낙태",
    "중독",
    "자살",
    "자해",
    "변호사",
    "법원",
    "법적",
    "재판",
    "고소장",
    "고소를",
    "고소당",
    "고발",
    "합의금",
    "양육권",
    "체포",
    "파산",
    "해고",
    "권고사직",
    "구조조정",
    "퇴사",
    "퇴직",
    "사직",
    "징계",
    "인사평가",
    "인사 평가",
    "인사이동",
    "인사 이동",
    "승진",
    "감봉",
    "괴롭힘",
    "성희롱",
    "면접",
    "채용",
    "세금",
    "급여",
    "업무",
    "매출",
    "실적",
];
/// What daily life is about.
const LIFE: [&str; 276] = [
    "like",
    "liked",
    "love",
    "loved",
    "enjoy",
    "enjoyed",
    "prefer",
    "preferred",
    "hate",
    "favorite",
    "favourite",
    "fond",
    "hobby",
    "hobbies",
    "tea",
    "coffee",
    "food",
    "eat",
    "ate",
    "eating",
    "cook",
    "cooked",
    "cooking",
    "bake",
    "baked",
    "baking",
    "breakfast",
    "lunch",
    "dinner",
    "supper",
    "snack",
    "fruit",
    "bread",
    "soup",
    "drink",
    "sleep",
    "slept",
    "nap",
    "dream",
    "tired",
    "rest",
    "rested",
    "worn out",
    "wore them out",
    "day",
    "morning",
    "evening",
    "night",
    "weekend",
    "holiday",
    "weather",
    "rain",
    "rained",
    "snow",
    "snowed",
    "sun",
    "sunny",
    "spring",
    "summer",
    "autumn",
    "winter",
    "walk",
    "walked",
    "walking",
    "run",
    "hike",
    "hiking",
    "swim",
    "swimming",
    "bike",
    "cycling",
    "garden",
    "gardening",
    "plant",
    "flower",
    "sea",
    "beach",
    "mountain",
    "forest",
    "river",
    "park",
    "travel",
    "trip",
    "cat",
    "dog",
    "pet",
    "bird",
    "music",
    "song",
    "sing",
    "singing",
    "guitar",
    "piano",
    "book",
    "read",
    "reading",
    "novel",
    "film",
    "movie",
    "game",
    "chess",
    "paint",
    "painting",
    "draw",
    "drawing",
    "photo",
    "dance",
    "dancing",
    "football",
    "tennis",
    "knit",
    "knitting",
    "family",
    "mother",
    "father",
    "mom",
    "mum",
    "dad",
    "parent",
    "sister",
    "brother",
    "grandmother",
    "grandfather",
    "aunt",
    "uncle",
    "cousin",
    "son",
    "daughter",
    "child",
    "children",
    "kid",
    "friend",
    "neighbor",
    "neighbour",
    "wife",
    "husband",
    "partner",
    "birthday",
    "name",
    "named",
    "nickname",
    "called",
    "live",
    "lived",
    "grew up",
    "hometown",
    "home",
    "house",
    "happy",
    "glad",
    "sad",
    "lonely",
    "calm",
    "nervous",
    "excited",
    "bored",
    "laugh",
    "laughed",
    "cheerful",
    "mood",
    "color",
    "colour",
    "clothes",
    "좋아",
    "싫어",
    "즐기",
    "즐겨",
    "사랑",
    "취미",
    "산책",
    "운동",
    "요리",
    "음식",
    "커피",
    "마시",
    "마셔",
    "마셨",
    "먹",
    "맛있",
    "간식",
    "과일",
    "잤",
    "낮잠",
    "피곤",
    "지쳤",
    "지쳐",
    "힘들",
    "쉬었",
    "쉬는",
    "하루",
    "아침",
    "점심",
    "저녁",
    "주말",
    "휴일",
    "날씨",
    "비가",
    "눈이 오",
    "눈이 내",
    "여름",
    "가을",
    "겨울",
    "햇볕",
    "햇살",
    "텃밭",
    "화분",
    "나무",
    "바다",
    "여행",
    "등산",
    "낚시",
    "수영",
    "자전거",
    "축구",
    "야구",
    "고양이",
    "강아지",
    "반려",
    "음악",
    "노래",
    "기타를",
    "피아노",
    "소설",
    "영화",
    "드라마",
    "게임",
    "그림",
    "사진",
    "뜨개",
    "가족",
    "엄마",
    "아빠",
    "어머니",
    "아버지",
    "부모",
    "할머니",
    "할아버지",
    "동생",
    "언니",
    "오빠",
    "누나",
    "아들",
    "친구",
    "이웃",
    "아내",
    "남편",
    "생일",
    "이름",
    "별명",
    "부른다",
    "불러",
    "살고",
    "산다",
    "살았",
    "고향",
    "집에",
    "집이",
    "기분",
    "기뻐",
    "기쁘",
    "행복",
    "즐거",
    "슬프",
    "슬퍼",
    "외로",
    "심심",
    "설레",
    "청소",
    "빨래",
    "수다",
    "정원을 가꾸",
    "외할머니",
    "외할아버지",
    "늦잠",
    "김밥",
    "볶음밥",
];
/// The same in one Korean syllable, which begins many other words.
const LIFE_KO: [&str; 9] = ["밥", "빵", "잠", "꿈", "봄", "꽃", "책", "춤", "딸"];
/// What can follow a noun in Korean.
const PARTICLES: [&str; 25] = [
    "을", "를", "이", "가", "은", "는", "도", "만", "과", "와", "에", "의", "으로", "로", "에서",
    "에게", "한테", "이랑", "랑", "이나", "부터", "까지", "처럼", "마다", "보다",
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

/// Whether the text is about daily life. "책을 읽었다" is and "책임을 물었다" is not, and
/// neither is "편집이 끝났다", where "집이" stands inside a word.
fn lives(text: &str) -> bool {
    let (english, korean): (Vec<_>, Vec<_>) = LIFE.iter().partition(|word| word.is_ascii());
    let begins = |word: &str| {
        let mut at = text.match_indices(word);
        at.any(|(at, _)| !text[..at].ends_with(char::is_alphanumeric))
    };
    let alone = |word: &str| {
        let rest = LIFE_KO.iter().find_map(|noun| word.strip_prefix(noun));
        rest.is_some_and(|rest| rest.is_empty() || PARTICLES.contains(&rest))
    };
    says(text, &english, false)
        || korean.into_iter().any(begins)
        || text.split(|c: char| !c.is_alphanumeric()).any(alone)
}

/// Whether the text names a paper for work that is no idiom of daily life.
fn documents(text: &str) -> bool {
    let plain = HOMELY
        .iter()
        .fold(text.to_lowercase(), |text, homely| text.replace(homely, ""));
    says(&plain, &DOCUMENTS, false)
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

/// Whether the message asks for something to be written for work. Somebody who tells that
/// writing it wore them out asks for nothing, and a letter to a friend is no work.
fn commissioned(text: &str) -> bool {
    text.split(['.', '?', '!', '\n']).any(|sentence| {
        let low = sentence.to_lowercase();
        let words: Vec<_> = low
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|word| !word.is_empty())
            .collect();
        let home = || says(sentence, &HOME, false);
        let paper = || says(sentence, &PAPERS, false) || (documents(sentence) && !home());
        let korean = || {
            let to = |ending| {
                let mut all = PARTNERS.iter();
                all.any(|who| sentence.contains(&format!("{who}{ending}")))
            };
            asks_korean(&words) && (paper() || ["에 ", "에게", "께", "한테"].into_iter().any(to))
        };
        let english = || {
            let to = |at: usize, who: &str| {
                let before = &words[at.saturating_sub(3)..at];
                says(who, &PARTNERS, false) && before.iter().any(|w| ["to", "for"].contains(w))
            };
            let mut all = words.iter().enumerate();
            asks_english(&words) && (paper() || all.any(|(at, who)| to(at, who)))
        };
        korean() || english()
    })
}

/// "작성해 줘", "초안 좀 부탁해" or "써줄래", but not "쓰느라 지쳤으니 위로해 줘".
fn asks_korean(words: &[&str]) -> bool {
    const ASKING: [&str; 7] = ["줘", "줄", "주세요", "주실", "주라", "주시", "부탁"];
    const BETWEEN: [&str; 6] = ["좀", "한번", "다시", "빨리", "작성", "하나"];
    let asking = |word: &str| ASKING.iter().any(|ending| word.contains(ending));
    words.iter().enumerate().any(|(at, word)| {
        let making = MAKING_KO.iter().any(|stem| word.starts_with(stem));
        let mut later = words[at + 1..].iter();
        let next = later.find(|word| !BETWEEN.contains(word));
        making && (asking(word) || next.is_some_and(|next| asking(next)))
    })
}

/// "Draft it", "please draft it" or "can you help me draft it".
fn asks_english(words: &[&str]) -> bool {
    const LEADS: [&str; 20] = [
        "please", "can", "could", "would", "will", "you", "help", "me", "i", "need", "want", "to",
        "let's", "now", "ok", "okay", "hey", "hi", "then", "also",
    ];
    let verb = words.iter().position(|word| !LEADS.contains(word));
    // "I write reports" and "I need to write a report" tell. Only a "you" in front asks.
    let asked = |at: usize| words[0] != "i" || words[..at].contains(&"you");
    verb.is_some_and(|at| MAKING.contains(&words[at]) && asked(at))
}

/// Whether this message is about work. What runs comes first and the words only tell the rest:
/// a declared piece of work is work whatever it says, and someone who tells a companion that
/// a deadline wore them out is not working.
pub fn focus(context: Context, words: &str) -> Focus {
    let task = || technical(words) || says(words, &TASK, false) || commissioned(words);
    let work = match context {
        Context::Work => true,
        Context::Worker => task() || says(words, &JOB, false),
        Context::Companion => task(),
    };
    if work { Focus::Work } else { Focus::Casual }
}

/// Whether something from real life may enter a fictional space by itself: a thing of daily
/// life without work details or sensitive information. What these words cannot place stays out.
/// The space then knows a little less, and nobody reads there what they told in confidence.
/// It holds back nothing that the person says to the agent.
pub fn everyday(text: &str) -> bool {
    // A long number is an account, a phone or an identity.
    let long = text
        .split(|c: char| !(c.is_ascii_digit() || c == '-'))
        .any(|run| run.chars().filter(char::is_ascii_digit).count() >= 7);
    !technical(text)
        && !long
        && !says(text, &TASK, false)
        && !says(text, &JOB, false)
        && !says(text, &PAPERS, false)
        && !documents(text)
        && !says(text, &MATTERS, false)
        && !says(text, &PRIVATE, true)
        && lives(text)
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
            "Codecs of a clientele that loves films", // words that only contain a work word
            "Jun grew up by the sea and has two sisters",
            "Their nickname is Bean",
            "Work wore them out, so they went to bed early after dinner",
            "They fired up the grill with friends",
            "They play on a tennis court every weekend",
            "고소한 커피를 좋아한다",
            "이웃과 인사하고 저녁을 먹었다",
            "요즘 일이 많아서 피곤하다",
            "주말마다 동생과 등산을 간다",
            "They walk the dog for thirty minutes every morning",
            "They love a quote from their favourite novel",
            "The child went down the slide all day",
            "They check the weather report at breakfast",
            "자기 전에 책을 읽는다",
            "봄, 꽃",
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
            // Health, law and staff, also beside something from daily life.
            "They had surgery on Monday and slept all day",
            "The family sees a lawyer about the house",
            "A friend got fired last week",
            "They were laid off in spring",
            "수술을 받고 하루 종일 잤다",
            "어머니가 암에 걸려 투병 중이다",
            "이웃을 상대로 고소장을 냈다",
            "친구가 회사에서 해고됐다",
            "이번 승진에서 떨어져 기분이 나쁘다",
            "올해 매출이 떨어져 힘들다",
            // Nothing says that these are about daily life.
            "They will not be kept on after March",
            "The board votes on the merger next Tuesday",
            "다음 달에 지분을 넘기기로 했다",
            "일이 틀어진 책임을 지기로 했다",
            "글의 편집이 끝났다",
            "경비가 늘었다",
            "They wrote a report until late at night",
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
        let told = |context, words: &str| {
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
                context,
            };
            let notes = psys_outlets::seat_test::block(plug.at(&input, &cx));
            notes.unwrap().len()
        };
        for words in ["Plan the garden party", "오늘 일정 정리해 줘"] {
            assert_eq!(told(Context::Companion, words), 1, "{words}");
            assert_eq!(told(Context::Work, words), 0, "{words}");
        }
        assert_eq!(told(Context::Companion, "Fix the bug in parser.rs"), 0);
    }

    #[test]
    fn a_working_message_is_no_small_talk() {
        use Context::{Companion, Work, Worker};
        for (words, worker, companion) in [
            ("How was your day?", Focus::Casual, Focus::Casual),
            ("오늘 뭐 했어?", Focus::Casual, Focus::Casual),
            ("Fix the bug in parser.rs", Focus::Work, Focus::Work),
            ("이 코드 왜 안 돌아가?", Focus::Work, Focus::Work),
            // A paper for work is work, whoever is asked for it.
            ("고객에게 보낼 견적서를 작성해 줘", Focus::Work, Focus::Work),
            (
                "거래처에 보낼 송장 초안 작성해 줘",
                Focus::Work,
                Focus::Work,
            ),
            ("회의록 좀 정리해줄래?", Focus::Work, Focus::Work),
            (
                "거래처에 보낼 메일 하나 써 주세요",
                Focus::Work,
                Focus::Work,
            ),
            (
                "Can you draft a quote for the harbour office?",
                Focus::Work,
                Focus::Work,
            ),
            (
                "Write an email to our client about Friday",
                Focus::Work,
                Focus::Work,
            ),
            // To tell of it is no task, and neither is a paper for a friend.
            (
                "견적서 쓰느라 지쳤으니 위로해 줘",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "오늘 보고서 작성하느라 힘들었어",
                Focus::Work,
                Focus::Casual,
            ),
            (
                "할머니께 보낼 생일 카드 써 줘",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "I had to write a report all day",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "Write me a poem about the sea",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "Summarize this report for my mother",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "Write a report card for my cat",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "Make tea that is ready in five minutes",
                Focus::Casual,
                Focus::Casual,
            ),
            (
                "아들 학교 숙제로 낼 보고서 좀 써 줘",
                Focus::Work,
                Focus::Casual,
            ),
            ("Draft the quarterly report", Focus::Work, Focus::Work),
            // The same words are a task for one agent and a sigh to another.
            ("The deadline wore me out today", Focus::Work, Focus::Casual),
            (
                "프로젝트 마감이라 오늘 너무 힘들었어",
                Focus::Work,
                Focus::Casual,
            ),
        ] {
            assert_eq!(focus(Work, words), Focus::Work, "{words}");
            assert_eq!(focus(Worker, words), worker, "{words}");
            assert_eq!(focus(Companion, words), companion, "{words}");
        }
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
