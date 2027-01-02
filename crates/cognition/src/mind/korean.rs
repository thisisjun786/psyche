// SPDX-License-Identifier: AGPL-3.0-only
//! Korean particles. They attach to the word before them, so the same name
//! ends differently in every sentence: 프시케가, 프시케를, 프시케의.

/// Nouns that end like a word with a particle.
const NOUNS: &[&str] = &[
    "휴가",
    "평가",
    "참가",
    "허가",
    "증가",
    "추가",
    "사랑",
    "집들이",
    "나들이",
    "놀이",
    "맞이",
    "풀이",
    "고양이",
    "호랑이",
    "어린이",
    "회의",
    "강의",
    "주의",
    "고속도로",
    "전용도로",
    "순환도로",
    "간선도로",
    "우회도로",
    "지하도로",
    "해안도로",
    "일반도로",
    "유료도로",
    "자전거도로",
    "활주로",
    "교차로",
    "을지로",
    "해상도",
    "만족도",
    "선호도",
    "난이도",
    "정확도",
    "신뢰도",
    "중요도",
    "완성도",
    "인지도",
    "충성도",
    "숙련도",
    "민감도",
    "투명도",
    "친밀도",
    "유사도",
    "복잡도",
    "심각도",
    "강원도",
    "경기도",
    "충청도",
    "충청북도",
    "충청남도",
    "전라도",
    "전라북도",
    "전라남도",
    "경상도",
    "경상북도",
    "경상남도",
    "황해도",
    "평안도",
    "함경도",
    "울릉도",
    "거제도",
    "강화도",
    "여의도",
    "영종도",
    "백령도",
    "안면도",
    "연평도",
    "전문가",
    "평론가",
    "음악가",
    "소설가",
    "사업가",
    "정치가",
    "예술가",
    "작곡가",
    "건축가",
    "번역가",
];

/// What the syllable before a particle has to end with.
#[derive(Clone, Copy)]
enum Before {
    Consonant,
    Vowel,
    /// A vowel or ㄹ.
    Open,
    Any,
    /// "2만" and "이천만" are numbers and "3도" and "이십도" temperatures.
    NoNumber,
}

/// Particles that show that a word is not a name of an event.
const PLAIN: &[(&str, Before)] = &[
    ("은", Before::Consonant),
    ("이", Before::Consonant),
    ("을", Before::Consonant),
    ("는", Before::Vowel),
    ("가", Before::Vowel),
    ("를", Before::Vowel),
    ("와", Before::Vowel),
    ("랑", Before::Vowel),
    ("에", Before::Any),
    ("엔", Before::Any),
    ("에서", Before::Any),
    ("한테", Before::Any),
    ("께", Before::Any),
];

/// The others that do not change what a word names. Several ordinary nouns end
/// like these.
const MORE: &[(&str, Before)] = &[
    ("의", Before::Any),
    ("과", Before::Consonant),
    ("으로", Before::Consonant),
    ("로", Before::Open),
    ("에게", Before::Any),
    ("에게서", Before::Any),
    ("한테서", Before::Any),
    ("께서", Before::Any),
    ("까지", Before::Any),
    ("부터", Before::Any),
    ("처럼", Before::Any),
    ("도", Before::NoNumber),
    ("만", Before::NoNumber),
];

/// The number of the final consonant of a syllable, or 0 without one. `None`
/// for other scripts, whose final sound is unknown.
pub(super) fn last_sound(c: char) -> Option<u32> {
    ('가'..='힣')
        .contains(&c)
        .then(|| (c as u32 - '가' as u32) % 28)
}

fn without<'a>(word: &'a str, (particle, before): (&str, Before)) -> Option<&'a str> {
    let stem = word.strip_suffix(particle)?;
    let last = stem.chars().next_back()?;
    let sound = last_sound(last);
    let fits = match before {
        Before::Consonant => sound != Some(0),
        Before::Vowel => sound.is_none_or(|sound| sound == 0),
        Before::Open => sound.is_none_or(|sound| matches!(sound, 0 | 8)),
        Before::Any => true,
        Before::NoNumber => !number(stem),
    };
    (fits && !last.is_whitespace()).then_some(stem)
}

/// Whether the last word is a number that 만 or 도 can follow. Written out, a
/// last digit needs a unit before it, because 이사 and 오이 are nouns.
fn number(text: &str) -> bool {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or(text);
    let mut last = word.chars().rev();
    let unit = |c: Option<char>| c.is_some_and(|c| "십백천".contains(c));
    let ends = match last.next() {
        Some(c) if c.is_ascii_digit() => return true,
        Some(c) if "일이삼사오육칠팔구".contains(c) => unit(last.next()),
        end => unit(end),
    };
    let written = |c: char| c.is_ascii_digit() || "수몇일이삼사오육칠팔구십백천만억조".contains(c);
    ends && word.chars().all(written)
}

fn noun(word: &str) -> bool {
    NOUNS.iter().any(|noun| word.ends_with(noun))
}

/// Whether a word ends in a particle. Some depend on whether the syllable
/// before them has a final consonant, which "아이" and "가을" get wrong.
pub(super) fn particle(word: &str) -> bool {
    !noun(word) && PLAIN.iter().any(|rule| without(word, *rule).is_some())
}

/// The last word of `text` without its particles, so that 프시케가 and 프시케를
/// become the same key. A stem of one Korean syllable keeps them, because 종이
/// is not 종. Particles can follow each other, as in 에서는, so all of them go, up
/// to a noun of [`NOUNS`]. Without that 고속도로 would become 고속. A noun missing
/// there still loses its end. That is fine for a key that is made the same way
/// on both sides, but never show one. 제주도 is missing on purpose, because
/// people call the same island 제주.
///
/// PostgreSQL has the same rules in `psyche_atropos.stem`, and keeps what they
/// gave. Change both, with a migration.
#[must_use]
pub fn stem(text: &str) -> &str {
    let mut rest = text;
    while !noun(rest) {
        let rules = PLAIN.iter().chain(MORE);
        let Some(next) = rules
            .filter_map(|rule| without(rest, *rule))
            .min_by_key(|stem| stem.len())
        else {
            break;
        };
        let mut last = next.chars().rev().take_while(|c| !c.is_whitespace());
        let korean = last.next().is_some_and(|c| last_sound(c).is_some());
        if korean && last.next().is_none() {
            break;
        }
        rest = next;
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_the_same_with_every_particle() {
        for particle in [
            "",
            "가",
            "는",
            "를",
            "의",
            "와",
            "랑",
            "로",
            "도",
            "만",
            "에게",
            "에게서",
            "한테",
            "에서",
            "에서는",
            "에서의",
            "까지도",
            "부터",
            "처럼",
        ] {
            assert_eq!(stem(&format!("프시케{particle}")), "프시케", "{particle}");
            assert_eq!(stem(&format!("psyche{particle}")), "psyche", "{particle}");
        }
        for (word, name) in [
            ("민준이랑", "민준"),
            ("부산으로는", "부산"),
            ("서울로", "서울"),
            ("서울과", "서울"),
            ("선생님께서", "선생님"),
            ("고양이를", "고양이"),
            ("우리 프로젝트를", "우리 프로젝트"),
            ("C++를", "C++"),
            ("행복🍀가", "행복🍀"),
            ("이사만", "이사"),
            ("오이도", "오이"),
            ("인천만", "인천"),
            ("구조도", "구조"),
            ("이천만을", "이천만"),
            ("리나가", "리나"),
            ("고속도로에서", "고속도로"),
            ("고속도로로는", "고속도로"),
            ("해상도를", "해상도"),
            ("강원도에서도", "강원도"),
            ("강원도로", "강원도"),
            ("제주도에서", "제주"),
            ("전문가에게", "전문가"),
        ] {
            assert_eq!(stem(word), name);
        }
    }

    #[test]
    fn words_that_only_look_like_that_stay() {
        for word in [
            "종이",
            "집으로",
            "나는",
            "회의",
            "주간회의",
            "고양이",
            "여름휴가",
            "마을",
            "가을",
            "고속도로",
            "자전거도로",
            "활주로",
            "해상도",
            "고해상도",
            "강원도",
            "충청북도",
            "여의도",
            "전문가",
            "에서",
            "100만",
            "3도",
            "3천만",
            "삼천만",
            "총 수십만",
            "이십삼만",
            "이십도",
            "내 차를",
            "orchid",
            "",
            " ",
            "가",
        ] {
            assert_eq!(stem(word), word);
        }
    }
}
