// SPDX-License-Identifier: AGPL-3.0-only
//! Source syntax in model output. Only a complete expression can disambiguate
//! a label. Never apply these rules to secret files, form data or JSON scalars.

use super::{Field, Label, closes_pair, expression_end, readable_key};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::{Match, Regex};
use std::{cell::LazyCell, sync::LazyLock};

const IDENT: &str = "[a-zA-Z_]+";
const PATH: &str = r"[a-zA-Z_]+(?:\.[a-zA-Z_]+)*";

fn after_space(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if text.starts_with(r"\r") || text.starts_with(r"\n") || text.starts_with(r"\t") {
            text = &text[2..];
        } else {
            return text;
        }
    }
}

// Commas also separate configuration pairs and Python tuple elements.
// Require a still-open call on the same line to recognize an argument.
fn argument(before: &str) -> bool {
    if !before.ends_with(['(', ',']) {
        return false;
    }
    let mut depth = 0;
    for (i, ch) in before.char_indices().rev().take(1024) {
        match ch {
            '\n' | ';' => break,
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' => return before[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'),
            _ => {}
        }
    }
    false
}

fn first_word(rest: &str) -> &str {
    rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap()
}

fn constant(word: &str) -> bool {
    matches!(word, "True" | "False" | "None" | "null" | "true" | "false")
}

// A forwarded parameter, typed constant or variable can be the first
// operand of a longer expression. Keep its suffix for the boundary check.
fn simple_tail<'a>(name: &str, separator: &str, rest: &'a str) -> Option<&'a str> {
    if !separator.contains('=') {
        return None;
    }
    if rest.starts_with('$') {
        return super::VARIABLE.find(rest).map(|m| &rest[m.end()..]);
    }
    let symbol = first_word(rest);
    if symbol.is_empty() {
        return None;
    }
    ((separator.contains(':') && constant(symbol))
        || (separator.contains([' ', '\t'])
            && name
                .rsplit_once('.')
                .is_some_and(|(_, member)| member == symbol)))
    .then_some(&rest[symbol.len()..])
}

// The raw scan also sees escaped newlines and quotes in tool arguments.
// The decoded string goes through the same checks again.
pub(super) fn reference(text: &str, name: Match, start: usize) -> bool {
    static EXPRESSION: LazyLock<Regex> = LazyLock::new(|| {
        let args = format!(r"{PATH}(?:[ \t]*,[ \t]*{PATH})*");
        // Punctuation-only raw patterns and replacement backreferences.
        let pattern = r"r'(?:\\+[1-9]|[^a-zA-Z0-9'\r\n])+'";
        let call = format!(r"{PATH}\((?:{pattern},[ \t]*)?(?:{args})?\)");
        let space = r"(?:\s|\\[rnt])*";
        let choice = format!(r"{call} if {IDENT} else \({space}{call}{space}\)");
        let index = format!(r"{PATH}\[(?:[0-9]{{1,3}}|{IDENT})\]");
        let env_name = r#"(?:\\?"[A-Z_][A-Z_0-9]*\\?"|'[A-Z_][A-Z_0-9]*')"#;
        let env = format!(r"os\.(?:environ\[{env_name}\]|getenv\({env_name}\))");
        let key = r#"(?i:token|api_key|password|passwd|secret|access_token)"#;
        let key = format!(r#"(?:\\?"{key}\\?"|'{key}')"#);
        let lookup = format!(r"{PATH}(?:\.get\({key}\)|\[{key}\])");
        let offset = format!(r"{IDENT}[ \t]+[+-][ \t]+[0-9]{{1,3}}");
        Regex::new(&format!(
            r#"\A(?:{choice}|{call}|{env}|{lookup}|{index}|{offset}|(?P<numeric>{PATH}\([0-9]\))|(?P<member>{PATH}\.{IDENT}))"#
        ))
        .unwrap()
    });
    static PARAM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A(?:str|string|String|bytes|bool|int)[ \t]*[,)]").unwrap());
    let before = text[..name.start()].trim_end_matches([' ', '\t']);
    let separator = &text[name.end()..start];
    let rest = &text[start..];
    if let Some(suffix) = simple_tail(name.as_str(), separator, rest) {
        let end = suffix.trim_start_matches([' ', '\t']);
        if end.starts_with(['\r', '\n']) || end.starts_with(r"\n") || end.starts_with(r"\r") {
            return !super::EXPRESSION_CONTINUATION.is_match(after_space(end));
        }
        if end.is_empty()
            || end.starts_with([';', '"'])
            || (separator.contains(':') && end.starts_with([',', ')']))
        {
            return true;
        }
    }
    let container = before.trim_end_matches(['"', '\'', '\\']).trim_end();
    let argument = argument(before);
    if separator.contains(':') && argument && PARAM.is_match(rest) {
        return true;
    }
    // A keyword argument can forward the parameter with the same name.
    let word = first_word(rest);
    let typed = separator.contains(':') && separator.contains('=');
    if !word.is_empty() && separator.contains('=') {
        let end = rest[word.len()..].trim_start_matches([' ', '\t']);
        if argument
            && end.starts_with([',', ')'])
            && (constant(word)
                || word == name.as_str()
                || (word.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
                    && Field::of(word).is_some_and(|field| field.label == Label::Secret)))
        {
            return true;
        }
    }
    let Some(caps) = EXPRESSION.captures(rest) else {
        return false;
    };
    // A bare YAML field or shell assignment can hold a password that
    // resembles a call. Require syntax from the enclosing source as well.
    let suffix = &rest[caps.get(0).unwrap().end()..];
    let tail = suffix.trim_start_matches([' ', '\t']);
    let in_code = if separator.contains('=') {
        static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?:\A|[\s;{"']|\\[rnt])(?:let|const|var|mut)\z"#).unwrap()
        });
        let declared = DECLARATION.is_match(before);
        let target = name.as_str();
        let source = caps.get(0).unwrap().as_str();
        // INI and dotenv allow spaces around '='. Require independent
        // source syntax. A dotted password may itself end in "password".
        let member = caps.name("member").is_some();
        let receiver = |s: &str| s.starts_with("self.") || s.starts_with("this.");
        let forwarded = source.rsplit_once('.').is_some_and(|(_, field)| {
            let target = target.rsplit('.').next().unwrap();
            field == target
                && (field.bytes().any(|b| b.is_ascii_uppercase())
                    || (field.contains('_')
                        && super::has_part(
                            super::SECRET_NAMES,
                            &field.replace('_', "").to_ascii_uppercase(),
                        )))
        });
        let expression = if member {
            receiver(source) || receiver(target) || forwarded
        } else {
            let callee = source.split_once('(').map(|(f, _)| f);
            let call = callee
                .is_some_and(|f| f.len() == 1 || f.contains(['.', '_']) || source.ends_with("()"));
            let index = source.contains('.') && source.contains('[');
            let offset = source.ends_with(" + 1") || source.ends_with(" - 1");
            source.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                && (call || index || offset)
        };
        argument
            || typed
            || declared
            || (target.bytes().any(|b| b.is_ascii_lowercase())
                && (target.contains('.') || separator.contains([' ', '\t']))
                && expression)
    } else {
        (before.ends_with(['"', '\''])
            && container.ends_with(['{', ','])
            && tail.starts_with([',', '}']))
            || (tail.starts_with(',')
                && caps.name("member").is_some_and(|member| {
                    // A Go initializer can be a fragment of a longer struct.
                    // A capitalized YAML key alone says nothing about the value.
                    let key = if before.ends_with('\\') {
                        name.as_str()
                            .strip_prefix(['t', 'n'])
                            .unwrap_or(name.as_str())
                    } else {
                        name.as_str()
                    };
                    key.starts_with(|c: char| c.is_ascii_uppercase())
                        && member.as_str().rsplit('.').next() == Some(key)
                        && (before.is_empty()
                            || before.ends_with(['\n', '\\', '"'])
                            || before
                                .strip_suffix('{')
                                .is_some_and(|s| s.ends_with(|c: char| c.is_ascii_alphanumeric())))
                }))
    };
    if !in_code
        || (tail.starts_with(',') && separator.contains('=') && !argument)
        || before.ends_with("export")
        || (caps.name("numeric").is_some() && !(typed || argument))
        || caps.name("member").is_some_and(|m| {
            Field::of(m.as_str()).is_none()
                && !(argument
                    && (m.as_str().starts_with("self.") || m.as_str().starts_with("this.")))
        })
    {
        return false;
    }
    if tail.starts_with(['\r', '\n']) || tail.starts_with(r"\r") || tail.starts_with(r"\n") {
        let next = after_space(tail);
        // A Python block header is a new statement, not the condition
        // of a conditional expression on the preceding line.
        let header = next.starts_with("if ")
            && next
                .split(['\r', '\n', '\\'])
                .next()
                .is_some_and(|line| line.trim_end().ends_with(':'));
        return header || !super::EXPRESSION_CONTINUATION.is_match(next);
    }
    if suffix.len() != tail.len() && (tail.starts_with('#') || tail.starts_with("//")) {
        return tail
            .split_once('\n')
            .or_else(|| tail.split_once(r"\n"))
            .is_none_or(|(_, next)| !super::EXPRESSION_CONTINUATION.is_match(after_space(next)));
    }
    // A closing delimiter may be part of an unquoted password. Check
    // what follows it rather than accepting a prefix of the scalar.
    let after = tail.trim_start_matches([')', '}', '"', ']']);
    after.is_empty()
        || after.starts_with([',', ';'])
        || (after.len() < tail.len() && after.starts_with(char::is_whitespace))
}

// Python source may choose between a delimiter and its escaped spelling.
// An additional operand or tuple element makes this a different expression.
fn delimiter_choice(source: &str) -> bool {
    static CHOICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A'([[:punct:]])' if [A-Za-z_][A-Za-z_0-9]* else r'\\{1,2}([[:punct:]])'")
            .unwrap()
    });
    let Some(choice) = CHOICE.captures(source) else {
        return false;
    };
    if choice[1] != choice[2] {
        return false;
    }
    let tail = source[choice.get(0).unwrap().end()..].trim_start_matches([' ', '\t']);
    tail.is_empty()
        || tail.starts_with([';', '#'])
        || tail
            .strip_prefix('"')
            .is_some_and(|s| s.trim_start().starts_with([',', '}', ']']))
        || ((tail.starts_with(['\r', '\n']) || tail.starts_with(r"\n") || tail.starts_with(r"\r"))
            && !super::EXPRESSION_CONTINUATION.is_match(after_space(tail)))
}

pub(super) fn quoted(text: &str, name: Match, value: Match) -> bool {
    let key = name.as_str();
    let word = value.as_str();
    let prefix = &text[..name.start()];
    let after = &text[value.end() + 1..];
    let assigned = text[name.end()..value.start()].contains('=');
    if assigned && key.eq_ignore_ascii_case("token") && delimiter_choice(&text[value.start() - 1..])
    {
        return true;
    }
    if key.eq_ignore_ascii_case("Sec-WebSocket-Key") {
        // RFC 6455 section 4.1: the client sends a public 16-byte nonce.
        static UPGRADE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"(?i)["']upgrade["']\s*:\s*["']websocket["']"#).unwrap());
        return word.len() == 24
            && STANDARD.decode(word).is_ok_and(|v| v.len() == 16)
            && prefix
                .rsplit(['{', '\n'])
                .next()
                .is_some_and(|s| UPGRADE.is_match(s));
    }
    if !Field::of(key).is_some_and(|f| f.label == Label::Hint) {
        return false;
    }
    if assigned
        && word.starts_with(" -- ")
        && (prefix.ends_with('\\') || prefix.ends_with(r"\."))
        && closes_pair(text, value.start() - 1)
    {
        return true;
    }
    if !key.eq_ignore_ascii_case("key") {
        return false;
    }
    if assigned {
        return ["const ", "let ", "var "]
            .iter()
            .any(|p| prefix.ends_with(p))
            && word.bytes().all(|b| b.is_ascii_alphabetic())
            && readable_key(key, word);
    }
    static ITEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z][a-z]{3,}[0-9]\z").unwrap());
    prefix.trim_end().strip_suffix('{').is_some_and(|s| {
        s.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '{')
            || s.trim_end().ends_with([',', '{'])
    }) && after.trim_start().starts_with([',', '}'])
        && ITEM.is_match(word)
}

static ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{}|\\x[[:xdigit:]]{{2}}", super::JS_ESCAPE)).unwrap());
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    let escape = ESCAPE.as_str();
    let key = format!(r"(?:[a-zA-Z0-9_.-]|{escape})+");
    Regex::new(&format!(
        r#"(?P<key>{key})["'\x60]?[ \t]*\]?[ \t]*(?:(?P<typed>:[ \t]*&?{PATH}[ \t]*=)|[:=])[ \t]*"#
    ))
    .unwrap()
});

// A line break after a call or member may precede another operator.
// Keep the value until the same expression scanner sees a real boundary.
pub(super) fn pending(text: &str) -> usize {
    static START: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z_]+(?:[.(\[]|[ \t]*[\r\n`])").unwrap());
    static DELIMITER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A'(?:[[:punct:]](?:'|$)|$)").unwrap());
    if !text.contains(['=', ':']) {
        return text.len();
    }
    for caps in FIELD.captures_iter(text) {
        let start = caps.get(0).unwrap().end();
        let key = caps.name("key").unwrap();
        if (!START.is_match(&text[start..])
            && !DELIMITER.is_match(&text[start..])
            && simple_tail(key.as_str(), &text[key.end()..start], &text[start..]).is_none())
            || Field::of(key.as_str()).is_none()
        {
            continue;
        }
        let Some(end) = expression_end(text, start, false, &mut Default::default()) else {
            return start;
        };
        let tail = text[end..].trim();
        if tail.is_empty()
            || ["or", "and", "if", "else"]
                .iter()
                .any(|op| op.starts_with(tail))
        {
            return start;
        }
    }
    text.len()
}

// A scalar scan stops at the first space or quote. For a call or a
// fallback, that can leave the literal argument visible. Use the same
// expression boundary as the secret-container scan.
pub(super) fn literals(
    text: &str,
    found: &mut Vec<(usize, usize)>,
    protected: &impl Fn(usize) -> bool,
) {
    static EXPRESSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"\A{PATH}(?:::{IDENT})*(?:\[[^\]\r\n]+\])?(?:\(|(?:\s|\\[rnt])*(?:`|\+|&&|\|\||\?\?)|(?:\s|\\[rnt])+(?:if|or|and)[ \t])"#
        ))
        .unwrap()
    });
    static CONDITIONAL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A'[[:punct:]]'[ \t]+if[ \t]").unwrap());
    // Never read the backslash of a JSON-escaped opening quote as a
    // scalar. The decoded pass must still be able to read the whole string.
    static SCALAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"\A(?:\([ \t]*)*(?:(?i:[bcrfu]{0,2})(?:"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)')|([^"'\\{\[\s,;}]+))"#,
        )
        .unwrap()
    });
    // A cut expression in one JSON string cannot consume another field.
    static STRING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:\\.|[^"\\])*""#).unwrap());
    let strings = LazyCell::new(|| {
        if text.trim_start().starts_with(['{', '['])
            && serde_json::from_str::<serde_json::Value>(text).is_ok()
        {
            STRING.find_iter(text).collect::<Vec<_>>()
        } else {
            // Diagnostics can surround a JSON object with prose. Start at
            // each field's opening quote so quotes in the prose cannot
            // shift the string boundaries.
            super::JSON_KEY
                .find_iter(text)
                .filter_map(|key| {
                    let start = key.end();
                    if !text[start..].starts_with('"') {
                        return None;
                    }
                    let value = STRING.find_at(text, start)?;
                    (value.start() == start
                        && text[value.end()..].trim_start().starts_with([',', '}']))
                    .then_some(value)
                })
                .collect()
        }
    });
    let mut covered = 0;
    for caps in FIELD.captures_iter(text) {
        let name = caps.name("key").unwrap();
        let start = caps.get(0).unwrap().end();
        let escaped = name.as_str().contains('\\');
        let rest = &text[start..];
        static MEMBER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!(r"\A{PATH}\.{IDENT}")).unwrap());
        static TUPLE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!(r"\A{PATH}(?:\[[^\]\r\n]+\])?[ \t]*,")).unwrap());
        let assignment = text[name.end()..start].contains('=');
        let tuple =
            assignment && TUPLE.is_match(rest) && !argument(text[..name.start()].trim_end());
        let expression = tuple
            || (assignment && CONDITIONAL.is_match(rest) && !delimiter_choice(rest))
            || EXPRESSION.is_match(rest)
            || simple_tail(name.as_str(), &text[name.end()..start], rest)
                .is_some_and(|tail| super::EXPRESSION_CONTINUATION.is_match(after_space(tail)))
            || MEMBER.find(rest).is_some_and(|member| {
                let tail = &rest[member.end()..];
                (tail.starts_with(char::is_whitespace) || tail.starts_with(r"\n"))
                    && super::EXPRESSION_CONTINUATION.is_match(after_space(tail))
            });
        if start < covered || (!escaped && !expression && caps.name("typed").is_none()) {
            continue;
        }
        let decoded = ESCAPE.replace_all(name.as_str(), |m: &regex::Captures| {
            u32::from_str_radix(m[0][2..].trim_matches(['{', '}']), 16)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or(char::REPLACEMENT_CHARACTER)
                .to_string()
        });
        let Some(field) = Field::of(&decoded) else {
            continue;
        };
        if (expression || caps.name("typed").is_some()) && reference(text, name, start) {
            continue;
        }
        let enclosing = strings
            .get(strings.partition_point(|s| s.end() <= start))
            .filter(|s| s.start() < start);
        // Escaped source inside a JSON string is read again by json_fields.
        // Replacing a partial escape here would invalidate the wrapper.
        if !expression && enclosing.is_some_and(|s| s.as_str().contains('\\')) {
            continue;
        }
        if expression && field.label == Label::Secret {
            if let Some(string) = enclosing {
                covered = string.end() - 1;
                found.push((string.start() + 1, covered));
                continue;
            }
            covered =
                expression_end(text, start, false, &mut Default::default()).unwrap_or_else(|| {
                    // An unmatched opener in prose has no trustworthy
                    // closing delimiter. Do not swallow unrelated lines.
                    if text[name.end()..start].trim() == ":" {
                        text[start..].find('\n').map_or(text.len(), |n| start + n)
                    } else {
                        text.len()
                    }
                });
            if text[..covered].ends_with(')') {
                let suffix = &text[covered..];
                covered += suffix
                    .find(|c: char| c.is_whitespace() || ",;)]}".contains(c))
                    .unwrap_or(suffix.len());
            }
            // A top-level comma may continue a Python tuple. Do not
            // hide only the call and leave the next literal in clear text.
            if assignment && !argument(text[..name.start()].trim_end()) {
                static SIBLING: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(&format!(r"\A[ \t]*{}[ \t]*=", super::FIELD_NAME)).unwrap()
                });
                while let Some(rest) = text[covered..]
                    .trim_start_matches([' ', '\t'])
                    .strip_prefix(',')
                {
                    if SIBLING.is_match(rest)
                        || rest.trim_start_matches([' ', '\t']).starts_with('\n')
                    {
                        break;
                    }
                    let next = text.len() - rest.len();
                    covered = expression_end(text, next, false, &mut Default::default())
                        .unwrap_or(text.len());
                }
            }
            found.push((start, covered));
        } else if (escaped || caps.name("typed").is_some())
            && let Some(caps) = SCALAR.captures(&text[start..])
            && let Some(value) = caps.iter().skip(1).flatten().next()
            && field.hides(value.as_str())
            && (!super::package_version(&decoded, value.as_str()) || protected(start))
        {
            found.push((start + value.start(), start + value.end()));
        }
    }
}
