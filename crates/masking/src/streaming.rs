// SPDX-License-Identifier: MIT
use super::{CODE_PHRASE, FIELD_PATTERNS, Field, KOREAN_LABEL, PREFIX, token_char};
use regex::Regex;
use std::sync::LazyLock;

// Keep the value of an unfinished field. Even a value which looks harmless
// now can become a credential after the next digit or closing quote.
fn field_start(text: &str) -> usize {
    let mut start = text.len();
    // The writer needs several digits to recognize a code. Keep the first
    // one too, using its exact label, quote and separator grammar.
    for rule in [&*KOREAN_LABEL, &*CODE_PHRASE] {
        if let Some(value) = rule
            .captures_iter(text)
            .last()
            .and_then(|caps| caps.name("value"))
            && value.end() == text.len()
        {
            start = start.min(value.start());
        }
    }
    if text.contains(['"', '\'']) {
        for pattern in &FIELD_PATTERNS.0 {
            if let Some(caps) = pattern.open.captures(text)
                && Field::of(&caps["name"]).is_some()
                && let Some(value) = caps.name("value")
            {
                start = start.min(value.start());
            }
            // A plain label can be prose. The closing quote alone is
            // insufficient: the next word may itself become a field name.
            if pattern.plain {
                for caps in pattern.closed.captures_iter(text) {
                    let Some(value) = caps.name("value") else {
                        continue;
                    };
                    let after = &text[value.end() + 1..];
                    if Field::of(&caps["name"]).is_some()
                        && !after.contains(['\n', '\r', ',', ';', '}', ']', ':', '='])
                    {
                        start = start.min(value.start());
                    }
                }
            }
        }
    }
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([a-z_][a-z0-9_.-]*|[\p{Hangul}]+)\s*[:=：]\s*([^\s,;|"']+)[ \t]*\z"#)
            .unwrap()
    });
    if let Some(caps) = VALUE.captures(text)
        && Field::of(&caps[1]).is_some()
        && let Some(value) = caps.get(2)
    {
        start = start.min(value.start());
    }
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)(?:bearer[ \t]+|"#,
            r#"(?:authorization|x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token)\s*:\s*"?|"#,
            r#"(?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis|amqp)://[^:\s]+:|\d{8,}:)"#,
            r#"([^\s@"']+)\z"#
        )).unwrap()
    });
    static USER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:https?|wss?|git|ssh|ftp|ftps|sftp)://([^\s:@/]+)\z").unwrap()
    });
    if let Some(value) = USER.captures(text).and_then(|c| c.get(1)) {
        start = start.min(value.start());
    }
    if let Some(caps) = CREDENTIAL.captures(text)
        && let Some(value) = caps.get(1)
    {
        start = start.min(value.start());
    }
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)authorization:\s*([a-z][\w.+-]*\s+)\z").unwrap());
    if let Some(value) = SCHEME.captures(text).and_then(|c| c.get(1)) {
        start = start.min(value.start());
    }
    start
}

/// First byte which may still be part of a recognized key in a later piece.
/// Offsets refer to the input before `file_content` replaces complete keys.
pub fn undecided_start(text: &str) -> usize {
    let mut start = field_start(text);
    if let Some(head) = text.strip_suffix('@') {
        start = start.min(field_start(head));
    }
    let word = text
        .trim_end_matches(|c| token_char(c) || matches!(c, '.' | '='))
        .len();
    for (i, _) in text[word..].char_indices() {
        let at = word + i;
        let tail = &text[at..];
        if "eyJ".starts_with(tail) || tail.starts_with("eyJ") {
            return at.min(start);
        }
        if text[..at].ends_with(|c| token_char(c) && c != '-') {
            continue;
        }
        if PREFIX
            .rules
            .iter()
            .any(|(prefix, _, _)| prefix.starts_with(tail) || tail.starts_with(prefix))
        {
            start = start.min(at);
            break;
        }
    }
    start
}
