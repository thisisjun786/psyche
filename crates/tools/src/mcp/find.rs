// SPDX-License-Identifier: AGPL-3.0-only
//! Two fixed tools in place of every definition. The opening then keeps its
//! size and its bytes, and the definitions a task needs arrive as results.
use super::{Listed, Server, Servers};
use psys_types::{ActResult, Json, Tool};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::sync::Arc;

/// Looks up tools of the external servers. It changes nothing.
pub const FIND: &str = "find_tools";
/// Calls a tool that [`FIND`] returned, under the host's usual approval.
pub const CALL: &str = psys_types::CALL_TOOL;
/// Definitions in one result. The model sees at most 48 KiB of it.
const SHOWN: usize = 10;
const ROOM: usize = 32 * 1024;
const NAMES: usize = 4 * 1024;

/// The tools to put into the opening for these servers. They name the servers
/// from the settings alone, so nothing has to be running.
#[must_use]
pub fn discovery<'a>(servers: impl Iterator<Item = &'a Server>) -> Vec<Tool> {
    let mut about = String::from(
        "Find tools of the connected servers by what they do, with their arguments. \
         Leave out the query to list the names. Servers:",
    );
    let mut names = Vec::new();
    for server in servers.filter(|server| !server.eager) {
        let _ = write!(about, "\n- {}", server.name);
        if !server.about.is_empty() {
            let _ = write!(about, ": {}", server.about);
        }
        names.push(&server.name);
    }
    if names.is_empty() {
        return Vec::new();
    }
    let find = json!({"type":"object","additionalProperties":false,"properties":{
        "query":{"type":"string","description":"A few English words, or a tool's exact name."},
        "server":{"type":"string","enum":names}}});
    let call = json!({"type":"object","additionalProperties":false,
        "required":["name","arguments"],"properties":{
            "name":{"type":"string","description":"The name as find_tools gave it."},
            "arguments":{"type":"object","description":"What the tool's own schema asks for."}}});
    let tool = |name: &str, about: String, schema: Value| Tool {
        name: name.into(),
        about,
        schema: Json(schema.to_string()),
    };
    vec![
        tool(FIND, about, find),
        tool(CALL, format!("Call one tool that {FIND} returned."), call),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Called {
    name: String,
    arguments: Value,
}

/// The tool and arguments inside a [`CALL`].
#[must_use]
pub fn called(args: &str) -> Option<(String, String)> {
    let Called { name, arguments } = serde_json::from_str(args).ok()?;
    match arguments {
        Value::Object(_) => Some((name, arguments.to_string())),
        // Some models send the object as text.
        Value::String(text) => Some((name, text)),
        _ => None,
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    #[serde(default)]
    query: String,
    server: Option<String>,
}

/// How well a tool fits, zero if not at all. A word in the name counts most.
fn score(tool: &Listed, server: &Server, query: &str, words: &[String]) -> usize {
    if tool.name == query || tool.tool == query {
        return usize::MAX;
    }
    let name = tool.name.to_lowercase();
    let about = tool.about.to_lowercase();
    let kind = server.about.to_lowercase();
    words
        .iter()
        .map(|word| {
            6 * usize::from(name.contains(word))
                + 2 * usize::from(about.contains(word))
                + usize::from(kind.contains(word))
        })
        .sum()
}

impl Servers {
    /// Answer a [`FIND`] call.
    pub async fn find(self: &Arc<Self>, args: &str) -> ActResult {
        let Query { query, server } = match serde_json::from_str(args) {
            Ok(query) => query,
            Err(error) => return ActResult::Failed(format!("invalid {FIND} arguments: {error}")),
        };
        let asked = |s: &Server| !s.eager && server.as_ref().is_none_or(|name| *name == s.name);
        if !self.servers().any(asked) {
            return ActResult::Failed("There is no such server.".into());
        }
        let (mut found, mut absent) = (Vec::new(), Vec::new());
        for (server, tools) in self.each(asked).await {
            match tools {
                Ok(tools) => found.push((server, tools)),
                Err(why) => absent.push(why),
            }
        }
        if found.is_empty() {
            return ActResult::Failed(format!("No server answered. {}", absent.join(" ")));
        }
        let mut text = describe(&found, &query);
        for why in absent {
            let _ = write!(text, "\nNot available now: {why}");
        }
        ActResult::Completed(text)
    }
}

fn describe(found: &[(Server, Arc<Vec<Listed>>)], query: &str) -> String {
    let query = query.trim();
    let words: Vec<_> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let all = found
        .iter()
        .flat_map(|(server, tools)| tools.iter().map(move |tool| (server, tool)));
    let mut ranked: Vec<_> = all
        .map(|(server, tool)| (score(tool, server, query, &words), tool))
        .collect();
    ranked.sort_by(|(a, one), (b, two)| b.cmp(a).then_with(|| one.name.cmp(&two.name)));
    let fits = ranked.iter().filter(|(score, _)| *score > 0).count();
    let mut text = String::new();
    let mut shown = 0;
    for (_, tool) in &ranked[..fits.min(SHOWN)] {
        let line = json!({"name":tool.name,"about":tool.about,"arguments":tool.schema}).to_string();
        // The best one is always whole.
        if shown > 0 && text.len() + line.len() > ROOM {
            break;
        }
        text.push_str(&line);
        text.push('\n');
        shown += 1;
    }
    let rest = if fits > 0 {
        &ranked[shown..fits]
    } else {
        &ranked[..]
    };
    if rest.is_empty() {
        if fits == 0 {
            text.push_str("The servers have no tools.");
        }
        return text;
    }
    text.push_str(match (fits, query.is_empty()) {
        (0, true) => "Ask for a name to get its arguments:",
        (0, false) => "Nothing matches. All names:",
        _ => "Also matching:",
    });
    let start = text.len();
    for (index, (_, tool)) in rest.iter().enumerate() {
        if text.len() - start + tool.name.len() > NAMES {
            let _ = write!(text, " and {} more", rest.len() - index);
            break;
        }
        let _ = write!(text, " {}", tool.name);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::{BETWEEN, Link};
    use super::*;

    fn server(name: &str, about: &str) -> Server {
        let link = Link::Http {
            url: "http://localhost".into(),
            token_env: None,
        };
        Server {
            about: about.into(),
            ..Server::new(name, link)
        }
    }

    fn tools(server: &str, all: &[(&str, &str)]) -> Arc<Vec<Listed>> {
        let read = |(name, about): &(&str, &str)| {
            let schema = json!({"properties":{"path":{"type":"string"}}});
            let tool = json!({"name":name,"description":about,"inputSchema":schema});
            Listed::read(server, &tool).unwrap()
        };
        Arc::new(all.iter().map(read).collect())
    }

    #[test]
    fn the_best_match_comes_first_with_its_arguments() {
        let found = [
            (
                server("files", "Documents on this computer"),
                tools(
                    "files",
                    &[("read_file", "Read a document"), ("move", "Move it")],
                ),
            ),
            (
                server("mail", "Letters"),
                tools("mail", &[("send", "Send a file by mail"), ("list", "")]),
            ),
        ];
        let first = |query: &str| {
            let text = describe(&found, query);
            serde_json::from_str::<Value>(text.lines().next().unwrap()).unwrap()
        };
        assert_eq!(first("read a FILE")["name"], "files__read_file");
        assert_eq!(first("mail__list")["name"], "mail__list");
        assert_eq!(first("list")["arguments"]["type"], "object");
        // The line about the server works as a category.
        assert!(describe(&found, "letters").contains("mail__list"));
        assert!(!describe(&found, "letters").contains("files__"));
        let names = describe(&found, "");
        assert!(names.contains("files__move") && !names.contains("properties"));
        assert!(describe(&found, "zebra").starts_with("Nothing matches."));
        assert_eq!(describe(&[], "x"), "The servers have no tools.");
    }

    #[test]
    fn three_hundred_tools_stay_within_what_the_model_sees() {
        let about = "Reads one of many things. ".repeat(40);
        let names: Vec<_> = (0..300).map(|n| format!("read_thing_{n}")).collect();
        let all: Vec<_> = names.iter().map(|n| (n.as_str(), about.as_str())).collect();
        let found = [(server("many", ""), tools("many", &all))];
        for query in ["read", ""] {
            let text = describe(&found, query);
            assert!(text.len() < psys_types::output::VIEW, "{}", text.len());
            assert!(text.ends_with("more"), "{text}");
        }
    }

    #[test]
    fn nothing_is_added_without_a_deferred_server() {
        assert!(discovery([].iter()).is_empty());
        let mut eager = server("files", "");
        eager.eager = true;
        assert!(discovery([eager].iter()).is_empty());
        let tools = discovery([server("mail", "Letters")].iter());
        assert_eq!([&*tools[0].name, &*tools[1].name], [FIND, CALL]);
        assert!(tools[0].about.ends_with("- mail: Letters"));
        assert!(!tools.iter().any(|tool| tool.name.contains(BETWEEN)));
    }

    #[test]
    fn a_call_names_its_tool_and_its_arguments() {
        let same = Some(("a__b".to_owned(), r#"{"x":1}"#.to_owned()));
        assert_eq!(called(r#"{"name":"a__b","arguments":{"x":1}}"#), same);
        assert_eq!(called(r#"{"name":"a__b","arguments":"{\"x\":1}"}"#), same);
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
