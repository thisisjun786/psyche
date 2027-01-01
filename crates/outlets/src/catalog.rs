// SPDX-License-Identifier: AGPL-3.0-only
//! The names of the file, shell and web tools and the arguments of their calls. A
//! gate judges a call by them, and a worker runs it. Parsing has no side effects and
//! authorizes nothing. `psys-tools` describes the tools to a model and runs them.
use serde::Deserialize;
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde_json::Value;

/// Lines of a `read` without a limit.
pub const DEFAULT_LIMIT: usize = 2_000;
pub const MAX_LIMIT: usize = 10_000;
pub const DEFAULT_TIMEOUT: u64 = 120;
pub const MAX_TIMEOUT: u64 = 30 * 60;
pub const MAX_QUERY: usize = 400;
pub const MAX_URL: usize = 2_048;

pub fn is_read(name: &str) -> bool {
    matches!(name, "find" | "grep" | "ls" | "read") || is_web(name)
}

/// Lookups that send a request off this computer. They change nothing.
pub fn is_web(name: &str) -> bool {
    matches!(name, "web_fetch" | "web_search")
}

fn root() -> String {
    ".".into()
}

fn first_line() -> usize {
    1
}

/// An explicit null is not an omitted limit.
fn given<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

/// How long a shell call may take. Background work has no limit of its own.
pub fn time_limit(timeout: Option<u64>, background: bool) -> Option<u64> {
    timeout.or((!background).then_some(DEFAULT_TIMEOUT))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Action {
    Read {
        path: String,
        #[serde(default = "first_line")]
        offset: usize,
        #[serde(default, deserialize_with = "given")]
        limit: Option<usize>,
        #[serde(default)]
        about: Option<String>,
    },
    Write {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        edits: Vec<Edit>,
    },
    Find {
        #[serde(default = "root")]
        path: String,
        /// A literal part of the path. Only a search by description does without.
        #[serde(default, deserialize_with = "given")]
        pattern: Option<String>,
        #[serde(default)]
        about: Option<String>,
    },
    Grep {
        #[serde(default = "root")]
        path: String,
        pattern: String,
        #[serde(default)]
        about: Option<String>,
    },
    Ls {
        #[serde(default = "root")]
        path: String,
    },
    Shell {
        command: String,
        #[serde(default, deserialize_with = "given")]
        timeout: Option<u64>,
        #[serde(default)]
        background: bool,
        #[serde(default)]
        about: Option<String>,
    },
    #[serde(rename = "web_fetch")]
    WebFetch {
        url: String,
        #[serde(default = "first_line")]
        offset: usize,
        #[serde(default)]
        about: Option<String>,
    },
    #[serde(rename = "web_search")]
    WebSearch {
        query: String,
    },
}

#[derive(Debug)]
pub struct Edit {
    pub old_text: String,
    pub new_text: String,
}

// Derived structs also accept positional arrays. Require a map at each edit
// and pass it straight to the derive so duplicate field names remain visible.
impl<'de> Deserialize<'de> for Edit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EditObject;

        impl<'de> Visitor<'de> for EditObject {
            type Value = Edit;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object with oldText and newText")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Edit, M::Error> {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Fields {
                    old_text: String,
                    new_text: String,
                }

                let fields = Fields::deserialize(MapAccessDeserializer::new(map))?;
                Ok(Edit {
                    old_text: fields.old_text,
                    new_text: fields.new_text,
                })
            }
        }

        deserializer.deserialize_map(EditObject)
    }
}

fn short(about: Option<&str>) -> Result<(), String> {
    if about.is_some_and(|about| about.chars().count() > MAX_QUERY) {
        return Err(format!("about must have at most {MAX_QUERY} characters"));
    }
    Ok(())
}

pub fn parse(name: &str, args: &str) -> Result<Action, String> {
    if !is_read(name) && !matches!(name, "edit" | "shell" | "write") {
        return Err("not available now".into());
    }
    if !args.trim_start().starts_with('{') {
        return Err("expected a JSON object of tool arguments".into());
    }
    // Only a known name can be the enum tag. Keep the original JSON intact
    // because converting through Value would discard duplicate keys.
    let action: Action = serde_json::from_str(&format!(r#"{{"{name}":{args}}}"#))
        .map_err(|error| format!("invalid {name} arguments: {error}"))?;
    match &action {
        Action::Read { path, .. }
        | Action::Write { path, .. }
        | Action::Edit { path, .. }
        | Action::Find { path, .. }
        | Action::Grep { path, .. }
        | Action::Ls { path }
            if path.is_empty() =>
        {
            return Err("path must be nonempty".into());
        }
        Action::Read {
            offset,
            limit,
            about,
            ..
        } => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT);
            if *offset == 0 || offset.checked_add(limit).is_none() {
                return Err("use a positive offset with room for the next page".into());
            }
            if !(1..=MAX_LIMIT).contains(&limit) {
                return Err(format!("limit must be between 1 and {MAX_LIMIT} lines"));
            }
            short(about.as_deref())?;
        }
        Action::Edit { edits, .. } => {
            if edits.is_empty() {
                return Err("provide at least one edit".into());
            }
            if let Some(index) = edits.iter().position(|edit| edit.old_text.is_empty()) {
                return Err(format!("edits[{index}].oldText must be nonempty"));
            }
        }
        Action::Find { pattern, about, .. } => {
            if pattern.as_deref().is_some_and(str::is_empty) {
                return Err("pattern must be nonempty".into());
            }
            if pattern.is_none() && about.as_deref().is_none_or(|about| about.trim().is_empty()) {
                return Err("provide a pattern, or say in about what the file is".into());
            }
            short(about.as_deref())?;
        }
        Action::Grep { pattern, about, .. } => {
            if pattern.is_empty() {
                return Err("pattern must be nonempty".into());
            }
            short(about.as_deref())?;
        }
        Action::WebFetch { url, offset, about } => {
            let host = ["https://", "http://"].iter().find_map(|scheme| {
                let (start, rest) = url.split_at_checked(scheme.len())?;
                start.eq_ignore_ascii_case(scheme).then_some(rest)
            });
            let host = host.and_then(|rest| rest.split(['/', '?', '#']).next());
            if url.len() > MAX_URL
                || !url.bytes().all(|b| b.is_ascii_graphic())
                || host.is_none_or(|host| host.is_empty() || host.contains(['@', '\\']))
            {
                return Err(format!(
                    "provide an http or https address of at most {MAX_URL} characters without a user name, spaces or unescaped letters"
                ));
            }
            if *offset == 0 {
                return Err("offset must be positive".into());
            }
            short(about.as_deref())?;
        }
        Action::WebSearch { query } => {
            if query.trim().is_empty() || query.chars().count() > MAX_QUERY {
                return Err(format!("query must have 1 to {MAX_QUERY} characters"));
            }
        }
        Action::Shell {
            command,
            timeout,
            about,
            ..
        } => {
            if command.trim().is_empty() || command.contains('\0') {
                return Err("provide a nonblank command without NUL".into());
            }
            if timeout.is_some_and(|limit| !(1..=MAX_TIMEOUT).contains(&limit)) {
                return Err(format!(
                    "timeout must be between 1 and {MAX_TIMEOUT} seconds"
                ));
            }
            short(about.as_deref())?;
        }
        _ => {}
    }
    Ok(action)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Called {
    name: String,
    arguments: Value,
    /// Words for the one who shortens the result. The tool never gets them.
    #[serde(default, rename = "about")]
    _about: Option<Value>,
}

/// How the optional `about` of a connected server's tool is described. A tool
/// whose own `about` means something else never carries these words.
pub const WANTED: &str = "What you need from the result, if it can be long. Only the lines that matter for it may come back at first. The result may leave this computer with it, so leave it out for private data. The tool itself never gets these words.";

/// Whether `about` in a call of this tool only speaks of its result.
#[must_use]
pub fn wants(schema: &str) -> bool {
    serde_json::from_str::<Value>(schema)
        .is_ok_and(|schema| schema["properties"]["about"]["description"] == WANTED)
}

/// What a call says it wants from its result, in words of the model.
#[must_use]
pub fn purpose(args: &str) -> Option<String> {
    let args: Value = serde_json::from_str(args).ok()?;
    let about = args.get("about")?.as_str()?.trim();
    (!about.is_empty()).then(|| about.to_owned())
}

/// The tool and arguments inside a call of [`CALL_TOOL`](psys_types::CALL_TOOL).
#[must_use]
pub fn called(args: &str) -> Option<(String, String)> {
    let Called {
        name, arguments, ..
    } = serde_json::from_str(args).ok()?;
    match arguments {
        Value::Object(_) => Some((name, arguments.to_string())),
        // Some models send the object as text.
        Value::String(text) => Some((name, text)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn web_requests_are_bounded_and_carry_no_login() {
        for url in ["https://docs.rs/ureq/?a=b#c", "HTTP://docs.rs"] {
            let args = json!({ "url": url }).to_string();
            assert!(matches!(
                parse("web_fetch", &args).unwrap(),
                Action::WebFetch { offset: 1, .. }
            ));
        }
        for url in [
            "",
            "docs.rs",
            "file:///etc/passwd",
            "https://",
            "https:///x",
            "https://me:key@docs/",
            "https://docs.rs/a b",
            "https://docs.rs/한",
            &format!("https://docs.rs/{}", "a".repeat(MAX_URL)),
        ] {
            assert!(parse("web_fetch", &json!({ "url": url }).to_string()).is_err());
        }
        assert!(parse("web_fetch", r#"{"url":"https://docs.rs","offset":0}"#).is_err());
        let about = |text: &str| {
            let args = json!({"url":"https://docs.rs","about":text});
            parse("web_fetch", &args.to_string())
        };
        assert!(about("").is_ok() && about(&"한".repeat(MAX_QUERY)).is_ok());
        assert!(about(&"a".repeat(MAX_QUERY + 1)).is_err());
        let query = |text: &str| parse("web_search", &json!({ "query": text }).to_string());
        assert!(query(&"한".repeat(MAX_QUERY)).is_ok());
        assert!(query(&"a".repeat(MAX_QUERY + 1)).is_err() && query("  ").is_err());
    }

    #[test]
    fn parses_all_tools_and_preserves_literal_text() {
        let Action::Edit { path, edits } = parse(
            "edit",
            r#"{"path":"f","edits":[{"oldText":" a ","newText":""},{"oldText":"b","newText":"\n"}]}"#,
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!(path, "f");
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].old_text, " a ");
        assert_eq!(edits[0].new_text, "");
        assert_eq!(edits[1].new_text, "\n");
        assert!(matches!(
            parse("find", r#"{"pattern":"*"}"#).unwrap(),
            Action::Find { path, pattern: Some(pattern), about: None } if path == "." && pattern == "*"
        ));
        assert!(matches!(
            parse("grep", r#"{"pattern":".*","path":"src"}"#).unwrap(),
            Action::Grep { path, pattern, .. } if path == "src" && pattern == ".*"
        ));
        assert!(matches!(parse("ls", "{}").unwrap(), Action::Ls { path } if path == "."));
        assert!(matches!(
            parse("read", r#"{"path":"f"}"#).unwrap(),
            Action::Read {
                offset: 1,
                limit: None,
                about: None,
                ..
            }
        ));
        let about = |text: &str| parse("read", &json!({"path":"f","about":text}).to_string());
        assert!(about("").is_ok() && about(&"한".repeat(MAX_QUERY)).is_ok());
        assert!(about(&"a".repeat(MAX_QUERY + 1)).is_err());
        assert!(matches!(
            parse("shell", r#"{"command":"pwd"}"#).unwrap(),
            Action::Shell {
                timeout: None,
                background: false,
                ..
            }
        ));
        assert!(matches!(
            parse("shell", r#"{"command":"pwd","background":true}"#).unwrap(),
            Action::Shell {
                background: true,
                ..
            }
        ));
        assert_eq!(time_limit(None, false), Some(DEFAULT_TIMEOUT));
        assert_eq!(time_limit(None, true), None);
        assert_eq!(time_limit(Some(9), true), Some(9));
        assert!(matches!(
            parse("write", r#"{"path":"f","content":""}"#).unwrap(),
            Action::Write { content, .. } if content.is_empty()
        ));
    }

    #[test]
    fn rejects_wrong_shapes_and_duplicate_keys_before_conversion() {
        for (name, args) in [
            ("ls", "[]"),
            ("ls", "{} {}"),
            ("ls", r#"{"path":null}"#),
            ("ls", r#"{"path":"a","p\u0061th":"b"}"#),
            ("read", r#"{"path":"f","limit":"2"}"#),
            ("read", r#"{"path":"f","limit":null}"#),
            ("read", r#"{"path":"f","offset":1.5}"#),
            ("write", r#"{"path":"f"}"#),
            ("write", r#"{"path":"f","content":true}"#),
            ("find", r#"{"pattern":"x","limit":1}"#),
            ("find", "{}"),
            ("find", r#"{"about":" "}"#),
            ("find", r#"{"pattern":"","about":"the parser"}"#),
            ("find", r#"{"pattern":null,"about":"the parser"}"#),
            ("grep", r#"{"pattern":""}"#),
            ("shell", r#"{"command":" "}"#),
            ("shell", r#"{"command":"pwd","timeout":null}"#),
            ("shell", r#"{"command":"pwd","background":null}"#),
            ("shell", r#"{"command":"pwd","background":"yes"}"#),
        ] {
            assert!(parse(name, args).is_err(), "{name} {args}");
        }
        for edits in [
            "[]",
            r#"[["a","b"]]"#,
            r#"[{"oldText":"","newText":"b"}]"#,
            r#"[{"oldText":"a","newText":"b","extra":1}]"#,
            r#"[{"oldText":"a","newText":"b","oldText":"c"}]"#,
            r#"[{"old_text":"a","new_text":"b"}]"#,
        ] {
            let args = format!(r#"{{"path":"f","edits":{edits}}}"#);
            assert!(parse("edit", &args).is_err(), "{args}");
        }
    }

    #[test]
    fn a_call_may_say_what_it_wants_from_the_result() {
        for (name, rest) in [
            ("shell", r#""command":"make""#),
            ("grep", r#""pattern":"x""#),
            ("find", r#""pattern":"x""#),
        ] {
            let with = |about: &str| format!(r#"{{{rest},"about":"{about}"}}"#);
            assert!(parse(name, &with("why it fails")).is_ok(), "{name}");
            assert!(parse(name, &with(&"a".repeat(MAX_QUERY + 1))).is_err());
            assert_eq!(purpose(&with(" why ")).as_deref(), Some("why"));
            assert_eq!(purpose(&with(" ")), None);
        }
        assert!(parse("find", r#"{"about":"where a token is refreshed"}"#).is_ok());
        for none in ["", "[]", "{}", r#"{"about":3}"#] {
            assert_eq!(purpose(none), None);
        }
    }

    #[test]
    fn a_call_names_its_tool_and_its_arguments() {
        let same = Some(("a__b".to_owned(), r#"{"x":1}"#.to_owned()));
        assert_eq!(called(r#"{"name":"a__b","arguments":{"x":1}}"#), same);
        assert_eq!(called(r#"{"name":"a__b","arguments":"{\"x\":1}"}"#), same);
        let about = r#"{"name":"a__b","arguments":{"x":1},"about":"the newest one"}"#;
        assert_eq!(called(about), same);
        assert_eq!(purpose(about).as_deref(), Some("the newest one"));
        for bad in [
            "",
            "{}",
            r#"{"name":"a__b"}"#,
            r#"{"name":"a","arguments":[]}"#,
        ] {
            assert_eq!(called(bad), None);
        }
    }
}
