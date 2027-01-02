// SPDX-License-Identifier: AGPL-3.0-only
//! Lines that carry nothing to remember: a command to the program, a greeting
//! or a goodbye on its own. They match each other perfectly, so one "hello"
//! would bring back every earlier one. They stay in the journal, and a direct
//! search still finds them.

/// Commands that only steer the session. With more words after it, as in
/// "/compact keep the API details", a line has content.
const COMMANDS: &[&str] = &[
    "bye", "clear", "compact", "config", "cost", "exit", "help", "login", "logout", "model",
    "models", "new", "q", "quit", "reset", "resume", "settings", "status", "usage",
];

/// Written without spaces. A line is idle if it consists of nothing else.
const PHRASES: &[&str] = &[
    "hello",
    "hellothere",
    "hi",
    "hithere",
    "hey",
    "heythere",
    "hiya",
    "howdy",
    "yo",
    "sup",
    "whatsup",
    "howareyou",
    "goodmorning",
    "goodafternoon",
    "goodevening",
    "goodnight",
    "bye",
    "byebye",
    "goodbye",
    "seeyou",
    "seeya",
    "seeyoulater",
    "thanks",
    "thankyou",
    "헬로",
    "헬로우",
    "안녕",
    "안녕하세요",
    "안녕하십니까",
    "안녕하셨어요",
    "안녕히계세요",
    "안녕히가세요",
    "하이",
    "하이하이",
    "ㅎㅇ",
    "방가",
    "반가워",
    "반갑습니다",
    "좋은아침",
    "좋은아침입니다",
    "굿모닝",
    "굿나잇",
    "잘자",
    "잘있어",
    "잘가",
    "바이",
    "바이바이",
    "또봐",
    "다음에봐",
    "나중에봐",
    "내일봐",
    "여기까지",
    "여기까지할게",
    "여기까지하자",
    "오늘은여기까지",
    "오늘은여기까지할게",
    "오늘은여기까지하자",
    "이만",
    "이만할게",
    "이만가볼게",
    "수고",
    "수고해",
    "수고했어",
    "수고하세요",
    "수고하셨습니다",
    "고생했어",
    "고마워",
    "고맙습니다",
    "감사합니다",
    "땡큐",
    "뭐하니",
    "뭐해",
    "뭐하냐",
    "뭐하고있어",
    "뭐하고있니",
    "거기있어",
    "있니",
];

/// With a greeting or alone, these only keep a conversation going. Recall answers
/// them with little. Unlike a greeting they may still say something worth keeping.
const SMALL_TALK: &[&str] = &[
    "today",
    "howsitgoing",
    "howisitgoing",
    "howsyourday",
    "howisyourday",
    "howwasyourday",
    "howdoyoufeel",
    "howareyoudoing",
    "howareyoufeeling",
    "whatareyoudoing",
    "whatsnew",
    "longtimenosee",
    "오늘",
    "오늘은",
    "오늘도",
    "요즘",
    "요새",
    "하루",
    "하루는",
    "하루도",
    "기분",
    "기분은",
    "기분이",
    "컨디션",
    "컨디션은",
    "어때",
    "어떄",
    "어떠니",
    "어떠냐",
    "어떠세요",
    "어땠어",
    "어땠니",
    "어떻게지내",
    "어떻게지냈어",
    "잘지내",
    "잘지냈어",
    "잘지냈니",
    "잘있었어",
    "잘잤어",
    "잘잤니",
    "밥먹었어",
    "밥은먹었어",
    "별일없지",
    "별일없어",
    "오랜만이야",
    "오랜만이네",
    "심심해",
    "심심하다",
    "반가워",
];

/// Longest line worth checking, in letters without spaces.
const LONGEST: usize = 40;

/// Whether the text is only a control command or small talk. `names` are those
/// of the participants, as in "안녕 Vexa".
pub(super) fn idle(text: &str, names: &[&str]) -> bool {
    made_of(text, names, &[])
}

/// Whether the text asks nothing that a memory would answer, as in "오늘 하루
/// 어때?". Every idle text is such a text.
pub(super) fn chat(text: &str, names: &[&str]) -> bool {
    made_of(text, names, SMALL_TALK)
}

fn made_of(text: &str, names: &[&str], more: &[&str]) -> bool {
    let text = text.trim();
    if let Some(command) = text.strip_prefix('/') {
        return COMMANDS.contains(&command.to_lowercase().as_str());
    }
    if text.chars().filter(|c| c.is_alphanumeric()).count() > LONGEST {
        return false;
    }
    // Digits and signs such as "+" can carry a value. Laughter cannot.
    let letters: String = text
        .chars()
        .filter(|c| {
            c.is_alphanumeric() && !"ㅋㅎㅠㅜ".contains(*c) || *c == 'ㅎ' && text.contains("ㅎㅇ")
        })
        .flat_map(char::to_lowercase)
        .collect();
    if letters.is_empty() {
        return text.contains(['ㅋ', 'ㅎ', 'ㅠ', 'ㅜ']);
    }
    let names: Vec<String> = names
        .iter()
        .map(|name| {
            let letters = name.chars().filter(|c| c.is_alphanumeric());
            letters.flat_map(char::to_lowercase).collect()
        })
        .filter(|name: &String| !name.is_empty())
        .collect();
    // Places up to which the letters are made of phrases, with one at least.
    let mut reached = vec![(false, false); letters.len() + 1];
    reached[0].0 = true;
    for at in 0..letters.len() {
        let (bare, greeted) = reached[at];
        if !(bare || greeted) || !letters.is_char_boundary(at) {
            continue;
        }
        let rest = &letters[at..];
        for phrase in PHRASES
            .iter()
            .chain(more)
            .filter(|phrase| rest.starts_with(**phrase))
        {
            let end = at + phrase.len();
            reached[end].1 = true;
            if letters[end..].starts_with('요') {
                reached[end + '요'.len_utf8()].1 = true;
            }
        }
        for name in names.iter().filter(|name| rest.starts_with(name.as_str())) {
            let to = &mut reached[at + name.len()];
            to.0 |= bare;
            to.1 |= greeted;
        }
    }
    reached[letters.len()].1
}

#[cfg(test)]
mod tests {
    use super::{chat, idle};

    #[test]
    fn small_talk_asks_for_no_memory() {
        for text in [
            "오늘 하루어때",
            "오늘 하루 어때?",
            "안녕 Vexa, 오늘 기분 어때요?",
            "요즘 잘 지내?",
            "How's it going today?",
            "안녕",
        ] {
            assert!(chat(text, &["Vexa"]), "{text}");
        }
        for text in ["오늘 하루어때", "요즘 잘 지내?"] {
            assert!(!idle(text, &["Vexa"]), "{text}");
        }
        for text in [
            "오늘 뭐 했지?",
            "오늘 일정 어때?",
            "요즘 배포는 어때?",
            "어제 하루 어땠어?",
            "What did I do today?",
            "Vexa",
        ] {
            assert!(!chat(text, &["Vexa"]), "{text}");
        }
    }

    #[test]
    fn only_a_line_without_content_is_idle() {
        for text in [
            "헬로",
            "/exit",
            "/quit",
            " /clear ",
            "안녕!",
            "안녕하세요~",
            "안녕 Vexa",
            "뭐하니",
            "여기까지 할게",
            "여기까지 할게요.",
            "hello",
            "Hi there!",
            "Good morning",
            "ㅋㅋㅋ",
            "ㅎㅇ",
            "안녕 ㅎㅎ",
            "오늘은 여기까지!",
        ] {
            assert!(idle(text, &["Vexa", "Zev"]), "{text}");
        }
        for text in [
            "",
            "Vexa",
            "/etc/hosts",
            "/compact keep the API details",
            "/goal 배포까지",
            "안녕 사랑해는 어떤 노래야?",
            "hello world 예제 만들어줘",
            "고마워, 배포해줘",
            "네",
            "응 그렇게 해",
            "👍",
            "123",
            "여기까지 한 작업을 정리해줘",
            "아트로포스 이상한점없냐",
            "뭐하니 어제는?",
            "High",
            "hint",
        ] {
            assert!(!idle(text, &["Vexa", "Zev"]), "{text}");
        }
    }
}
