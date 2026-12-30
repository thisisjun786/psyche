// SPDX-License-Identifier: AGPL-3.0-only
use super::{FIELD_PATTERNS, Field, KOREAN_LABEL, PREFIX, token_char};
use regex::Regex;
use std::sync::LazyLock;

// Keep the value of an unfinished field. Even a value which looks harmless
// now can become a credential after the next digit or closing quote.
fn field_start(text: &str) -> usize {
    let mut start = text.len();
    let line = text.rsplit('\n').next().unwrap_or_default();
    // A possible reference can still turn out to be a password starting
    // with '!'. Its right boundary is the end of the line.
    if let Some((mark, _)) = line
        .match_indices('!')
        .find(|(i, _)| line[..*i].trim_end().ends_with(':'))
    {
        start = text.len() - line.len() + mark;
    }
    // An anchor needs the line ending, and a short tagged value can still
    // grow into a key. Keep the same scalar boundary as the final pass.
    if line.contains('&')
        && let Some(caps) = super::YAML_SCALAR.captures(line)
        && caps.get(0).unwrap().end() == line.len()
        && Field::of(&caps["name"]).is_some()
    {
        start = start.min(text.len() - line.len() + caps.name("value").unwrap().start());
    }
    // A complete-match iterator can consume the next label as the previous
    // value. Look back from the suffix instead. A trailing '-' can still
    // become part of the code even though it is not a word boundary.
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)code(?:\s*[:=：]\s*|\s+is\s+)["'“‘]?([a-z0-9-]+)\z"#).unwrap()
    });
    if let Some(value) = CODE.captures(text).and_then(|c| c.get(1)) {
        start = start.min(value.start());
    }
    if let Some(value) = KOREAN_LABEL
        .captures_iter(text)
        .last()
        .and_then(|c| c.name("value"))
    {
        // A separator can itself look like the value until the first
        // character after the separator arrives.
        let rest = text[value.end()..].trim_start();
        if text[value.end()..].trim_matches([' ', '\t']).is_empty()
            || (matches!(value.as_str(), ":" | "=" | "：")
                && matches!(rest, "" | "\"" | "'" | "“" | "‘"))
        {
            start = start.min(value.start());
        }
    }
    if text.contains(['"', '\'']) {
        for pattern in &FIELD_PATTERNS.0 {
            // A cursor can still complete an escaped credential at its closing quote.
            if let Some(caps) = pattern.open.captures(text)
                && (Field::of(&caps["name"]).is_some() || super::pagination_token(&caps["name"]))
                && let Some(value) = caps.name("value")
            {
                start = start.min(value.start());
            }
            // A plain label can be prose. The closing quote alone is
            // insufficient: the next word may itself become a field name.
            if pattern.plain || text.contains('\n') {
                for caps in pattern.closed.captures_iter(text) {
                    let Some(value) = caps.name("value") else {
                        continue;
                    };
                    let after = &text[value.end() + 1..];
                    // In a two-word field the first quote after the separator
                    // can still decide whether the previous value was prose.
                    if (pattern.plain || value.as_str().contains('\n'))
                        && Field::of(&caps["name"]).is_some()
                        && !after.contains(['\n', '\r', ',', ';', '}', ']'])
                        && (!after.contains([':', '='])
                            || after.trim_end_matches([' ', '\t']).ends_with([':', '=']))
                    {
                        start = start.min(value.start());
                    }
                }
            }
        }
    }
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        // A later '&name=' can make this a form, where commas, bars and
        // semicolons are part of the value.
        Regex::new(r#"(?i)([a-z_][a-z0-9_.-]*|[\p{Hangul}]+)\s*[:=：]\s*([^\s"']+)[ \t]*\z"#)
            .unwrap()
    });
    // A non-secret assignment can contain another label in its value.
    // Resume at that value so `name=password:...` still sees `password`.
    let mut at = 0;
    while let Some(caps) = VALUE.captures_at(text, at) {
        let Some(value) = caps.get(2) else { break };
        if Field::of(&caps[1]).is_some() || super::pagination_token(&caps[1]) {
            start = start.min(value.start());
            break;
        }
        at = value.start();
    }
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)(?:bearer[ \t]+|authorization["']?\s*:\s*["']?(?:[a-z][\w.+-]*\s+)?|"#,
            r#"(?:x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token)\s*:\s*"?|"#,
            r#"(?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis|amqp)://[^:\s]+:|\d{8,}:)"#,
            r#"([^\s@"']+)\z"#
        )).unwrap()
    });
    static USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"://([^/\s?#@]+)\z").unwrap());
    if let Some(value) = USER.captures(text).and_then(|c| c.get(1)) {
        start = start.min(value.start());
    }
    if let Some(caps) = CREDENTIAL.captures(text)
        && let Some(value) = caps.get(1)
    {
        start = start.min(value.start());
    }
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)authorization["']?\s*:\s*["']?([a-z][\w.+-]*\s+)\z"#).unwrap()
    });
    if let Some(value) = SCHEME.captures(text).and_then(|c| c.get(1)) {
        start = start.min(value.start());
    }
    start
}

/// A newline terminates ordinary tokens. Labels, separators and open
/// quoted fields can still bind a value on the next line.
pub fn continues_line(text: &str) -> bool {
    let tail = text.trim_end();
    if tail.ends_with([':', '=', '：', '|'])
        || super::numbers::card_context(tail)
        || super::ends_in_name(tail.rsplit('\n').next().unwrap_or_default())
    {
        return true;
    }
    let name = tail
        .trim_end_matches(['"', '\''])
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .next()
        .unwrap_or_default();
    if !name.is_empty()
        && (Field::of(name).is_some()
            || super::pagination_token(name)
            || name.eq_ignore_ascii_case("code")
            || matches!(
                name,
                "비밀"
                    | "인증"
                    | "핀"
                    | "보안"
                    | "일회용"
                    | "시크릿"
                    | "로그인"
                    | "개인"
                    | "액세스"
                    | "자격"
            )
            || name.eq_ignore_ascii_case("api")
            || name.eq_ignore_ascii_case("authorization"))
    {
        return true;
    }
    // Look back to the colon, even across newlines. The writer accepts
    // marks on either side of a displayed line number. A trailing "!"
    // in ordinary prose has no such field context.
    static MARKS: LazyLock<Regex> = LazyLock::new(|| {
        let marks = format!(r"(?:\s*{}){{0,2}}", super::YAML_MARK);
        Regex::new(&format!(r"(?i):{marks}(?:\s*\n\d+\|{marks})?\z")).unwrap()
    });
    if MARKS.is_match(tail) {
        return true;
    }
    // A computed or escaped property may break before its separator.
    static JS_OWNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"({}){}\z", *super::JS_PATH, *super::JS_GAP)).unwrap()
    });
    if tail.ends_with('[')
        || ((tail.contains('[') || tail.contains(r"\u"))
            && JS_OWNER
                .captures(text)
                .is_some_and(|caps| super::secret_js_path(&caps[1])))
    {
        return true;
    }
    // Emitting a complete line must not discard its enclosing secret.
    // A closed group can still be the condition for a following branch.
    if text.contains(['[', ':', '=', '?']) {
        let mut examples = Vec::new();
        let (_, open) = super::secret_sections(text, text, &mut examples);
        if open {
            return true;
        }
        // A condition can end a line before the question mark arrives.
        // Ask the same scanner whether that continuation would be private.
        let candidate = format!("{text}? {{");
        return super::secret_containers(&candidate, &examples)
            .last()
            .is_some_and(|span| span.end == candidate.len());
    }
    false
}

/// Bytes a stream can forget after emitting unchanged, decided prose.
/// Keep the last words for an incomplete label. Even a completed phrase
/// with a harmless value can consume part of the next label, so dropping
/// it can change which later matches the writer sees.
pub fn discardable_prefix(text: &str) -> usize {
    // Dropping punctuation such as a header's colon can make later text
    // look like a YAML field starting a new line.
    if !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')
        || super::CODE_PHRASE.is_match(text)
        || KOREAN_LABEL.is_match(text)
    {
        return 0;
    }
    let Some(word) = text.split_whitespace().rev().nth(4) else {
        return 0;
    };
    word.as_ptr() as usize - text.as_ptr() as usize
}

/// First byte which may still be part of a recognized key in a later piece.
/// Offsets refer to the input before `file_content` replaces complete keys.
pub fn undecided_start(text: &str) -> usize {
    let mut start = field_start(text)
        .min(super::numbers::pending(text))
        .min(super::code::pending(text));
    // The writer hides an open key as soon as BEGIN is complete. Never
    // release a partial marker while the rest may still arrive.
    if text.contains('-') {
        static OPEN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:-{1,5}|-----B(?:E(?:G(?:I(?:N[A-Z ]{0,59}-{0,4})?)?)?)?)\z").unwrap()
        });
        if let Some(marker) = OPEN.find(text) {
            start = start.min(marker.start());
        }
    }
    // Only an unfinished field needs to wait. A complete value can be
    // masked even when the surrounding object is still being streamed.
    if text.contains('{') {
        for key in super::JSON_KEY.find_iter(text) {
            let rest = &text[key.end()..];
            if rest.starts_with(['"', '[', '{'])
                && let Some(Err(error)) = serde_json::Deserializer::from_str(rest)
                    .into_iter::<serde_json::Value>()
                    .next()
                && error.is_eof()
            {
                start = start.min(key.end());
                break;
            }
        }
    }
    if let Some(head) = text.strip_suffix('@') {
        start = start.min(field_start(head));
    }
    let word = text
        .trim_end_matches(|c| token_char(c) || matches!(c, '.' | '='))
        .len();
    for (i, _) in text[word..].char_indices() {
        let at = word + i;
        let tail = &text[at..];
        if tail == "e"
            || ["ey", "ew", "e3"]
                .iter()
                .any(|prefix| tail.starts_with(prefix))
        {
            return at.min(start);
        }
        if text[..at].ends_with(|c| token_char(c) && c != '-') {
            continue;
        }
        if PREFIX
            .rules
            .iter()
            .any(|rule| rule.prefix.starts_with(tail) || tail.starts_with(rule.prefix))
        {
            start = start.min(at);
            break;
        }
    }
    start
}
