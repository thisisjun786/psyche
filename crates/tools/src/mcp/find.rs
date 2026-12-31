// SPDX-License-Identifier: AGPL-3.0-only
//! Two fixed tools in place of every definition. The opening then keeps its
//! size and its bytes, and the definitions a task needs arrive as results.
use super::{Fault, Listed, Server, Servers, shown};
use psys_types::{ActResult, Json, Tool, structured};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

/// Looks up tools of the external servers. It changes nothing.
pub const FIND: &str = structured::FIND_TOOL;
/// Calls a tool that [`FIND`] returned, under the host's usual approval.
pub const CALL: &str = psys_types::CALL_TOOL;
/// Tools described in one result of a search, and named in one list.
const SHOWN: usize = 10;
const LISTED: usize = 100;
/// Bytes of one result. The model sees at most 48 KiB of it.
const ROOM: usize = 32 * 1024;
const NAMES: usize = 4 * 1024;
/// Bytes of a tool's own words in a summary.
const ABOUT: usize = 400;
/// Exact names in one lookup.
const ASKED: usize = 50;

/// The tools to put into the opening for these servers. They name the servers
/// from the settings alone, so nothing has to be running.
#[must_use]
pub fn discovery<'a>(servers: impl Iterator<Item = &'a Server>) -> Vec<Tool> {
    let mut about = String::from(
        "Find tools of the connected servers by what they do, with a signature of \
         arguments and result. Ask with names for tools you know, and with neither \
         to list all names. Pass next as cursor for more. Servers:",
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
        "names":{"type":"array","items":{"type":"string"},"description":"Exact names, instead of a query."},
        "detail":{"type":"string","enum":["names","summary","full"],"description":"full adds the whole schemas. Usually summary is enough."},
        "cursor":{"type":"string","description":"The next of an earlier result, with the same other arguments."},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Detail {
    Names,
    Summary,
    Full,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    #[serde(default)]
    query: String,
    server: Option<String>,
    #[serde(default)]
    names: Vec<String>,
    detail: Option<Detail>,
    cursor: Option<String>,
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
        let invalid = |why: &str| {
            Fault {
                code: "invalid_arguments",
                effect_started: Some(false),
                next_step: "Fix the arguments and look again.",
                ..Fault::default()
            }
            .failed(why)
        };
        let query: Query = match serde_json::from_str(args) {
            Ok(query) => query,
            Err(error) => return invalid(&format!("invalid {FIND} arguments: {error}")),
        };
        let server = query.server.as_ref();
        let asked = |s: &Server| !s.eager && server.is_none_or(|name| *name == s.name);
        if !self.servers().any(asked) {
            return invalid("There is no such server.");
        }
        let (mut found, mut absent) = (Vec::new(), Vec::new());
        for (server, tools) in self.each(asked).await {
            match tools {
                Ok(tools) => found.push((server, tools)),
                Err(why) => absent.push(why),
            }
        }
        if found.is_empty() {
            return Fault {
                code: "unavailable",
                retryable: true,
                effect_started: Some(false),
                next_step: "Try once more, or go on without these tools.",
                ..Fault::default()
            }
            .failed(&format!("No server answered. {}", absent.join(" ")));
        }
        match describe(&found, &query) {
            Ok(mut answer) => {
                if !absent.is_empty() {
                    answer["unavailable"] = absent.into();
                }
                let json = answer.to_string();
                ActResult::Completed(structured::with_data("", &json, None))
            }
            Err(why) => invalid(&why),
        }
    }
}

/// One tool as a result shows it.
fn entry(tool: &Listed, detail: Detail) -> Value {
    let mut entry = json!({"name":tool.name,"signature":tool.signature()});
    let mut about = tool.about.clone();
    if detail == Detail::Full {
        entry["arguments"] = tool.schema.clone();
        if let Some(output) = &tool.output {
            entry["result"] = output.clone();
        }
    } else if about.len() > ABOUT {
        about.truncate(about.floor_char_boundary(ABOUT));
        about.push('…');
    }
    if !about.is_empty() {
        entry["about"] = about.into();
    }
    entry
}

/// A page of the answer as one JSON object. `next` is there while more follows.
fn describe(found: &[(Server, Arc<Vec<Listed>>)], asked: &Query) -> Result<Value, String> {
    let start = match &asked.cursor {
        None => 0,
        Some(cursor) => cursor
            .parse::<usize>()
            .map_err(|_| "cursor must be the next of an earlier result".to_owned())?,
    };
    let query = asked.query.trim();
    let all = found
        .iter()
        .flat_map(|(server, tools)| tools.iter().map(move |tool| (server, tool)));
    let mut answer = json!({});
    let mut detail = asked.detail.unwrap_or(Detail::Summary);
    let mut most = SHOWN;
    let mut notes = Vec::new();
    let chosen: Vec<&Listed> = if !asked.names.is_empty() {
        if !query.is_empty() {
            return Err("pass either names or a query".into());
        }
        if asked.names.len() > ASKED {
            return Err(format!("pass at most {ASKED} names"));
        }
        let mut seen = BTreeSet::new();
        let names = asked.names.iter().filter(|name| seen.insert(name.as_str()));
        let (mut chosen, mut missing) = (Vec::new(), Vec::new());
        for name in names {
            let mut same = all
                .clone()
                .filter(|(_, tool)| tool.name == *name || tool.name == shown(name));
            match same.next() {
                Some((_, tool)) => chosen.push(tool),
                None => missing.push(name.as_str()),
            }
        }
        if !missing.is_empty() {
            answer["missing"] = missing.into();
        }
        most = ASKED;
        chosen
    } else {
        let words: Vec<_> = query
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        let mut ranked: Vec<_> = all
            .map(|(server, tool)| (score(tool, server, query, &words), tool))
            .collect();
        ranked.sort_by(|(a, one), (b, two)| b.cmp(a).then_with(|| one.name.cmp(&two.name)));
        let fits = ranked.iter().filter(|(score, _)| *score > 0).count();
        if fits > 0 {
            ranked.truncate(fits);
        } else {
            detail = match asked.detail {
                Some(chosen) if query.is_empty() => chosen,
                _ => Detail::Names,
            };
            if !query.is_empty() {
                notes.push("Nothing matches. These are the names of all tools.");
            }
        }
        ranked.into_iter().map(|(_, tool)| tool).collect()
    };
    if chosen.is_empty() && asked.names.is_empty() {
        notes.push("The servers have no tools.");
    }
    let rest = chosen.get(start..).unwrap_or_default();
    let mut size = 0;
    let mut page = Vec::new();
    let (most, room) = match detail {
        Detail::Names => (LISTED, NAMES),
        _ => (most, ROOM),
    };
    for tool in rest.iter().take(most) {
        let one = match detail {
            Detail::Names => tool.name.as_str().into(),
            _ => entry(tool, detail),
        };
        let length = one.to_string().len() + 1;
        // The first one is always whole.
        if !page.is_empty() && size + length > room {
            break;
        }
        size += length;
        page.push(one);
    }
    if page.len() < rest.len() {
        answer["next"] = (start + page.len()).to_string().into();
        answer["total"] = chosen.len().into();
    }
    let silent = rest[..page.len()].iter().any(|tool| tool.output.is_none());
    if detail == Detail::Names {
        answer["names"] = page.into();
    } else {
        if silent {
            notes.push(
                "A result of type unknown is not declared. Call that tool once and look before you use it for many.",
            );
        }
        answer["tools"] = page.into();
    }
    if !notes.is_empty() {
        answer["note"] = notes.join(" ").into();
    }
    Ok(answer)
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
        let ask = |query: &str| describe(&found, &search(query)).unwrap();
        let first = |query: &str| ask(query)["tools"][0]["name"].clone();
        assert_eq!(first("read a FILE"), "files__read_file");
        assert_eq!(first("mail__list"), "mail__list");
        let list = &ask("list")["tools"][0];
        assert_eq!(list["signature"], "mail__list(a: {path?: string}): unknown");
        assert!(list.get("arguments").is_none());
        assert!(
            ask("list")["note"]
                .as_str()
                .unwrap()
                .contains("Call that tool once")
        );
        // The line about the server works as a category.
        assert!(ask("letters").to_string().contains("mail__list"));
        assert!(!ask("letters").to_string().contains("files__"));
        let all = json!([
            "files__move",
            "files__read_file",
            "mail__list",
            "mail__send"
        ]);
        assert_eq!(ask(""), json!({"names":all}));
        let none = ask("zebra");
        assert!(
            none["note"]
                .as_str()
                .unwrap()
                .starts_with("Nothing matches.")
        );
        assert_eq!(none["names"], all);
        let nothing = describe(&[], &search("x")).unwrap();
        assert!(nothing.to_string().contains("The servers have no tools."));
    }

    fn search(query: &str) -> Query {
        Query {
            query: query.into(),
            ..Query::default()
        }
    }

    #[test]
    fn several_tools_come_by_name_with_as_much_detail_as_asked() {
        let output = json!({"type":"object","required":["items"],"properties":{
            "next":{"type":"string"},
            "items":{"type":"array","items":{"type":"object","required":["id","total"],
                "properties":{"id":{"type":"string"},"total":{"type":"number"}}}}}});
        let list = json!({"name":"list.all","description":"Lists. ".repeat(100),"outputSchema":output,
            "inputSchema":{"properties":{"cursor":{"type":"string"}}}});
        let plain = json!({"name":"get"});
        let listed = [&list, &plain].map(|tool| Listed::read("crm", tool).unwrap());
        let name = listed[0].name.clone();
        let found = [(server("crm", ""), Arc::new(listed.to_vec()))];
        let ask = |detail| {
            let names = ["crm__list.all", "crm__get", "crm__get", "crm__gone"];
            let query = Query {
                names: names.map(Into::into).into(),
                detail,
                ..Query::default()
            };
            describe(&found, &query).unwrap()
        };
        let short = ask(None);
        assert_eq!(short["missing"], json!(["crm__gone"]));
        assert_eq!(short["tools"].as_array().unwrap().len(), 2);
        let shape = "{items: {id: string, total: number}[], next?: string}";
        let signature = format!("{name}(a: {{cursor?: string}}): {shape}");
        assert_eq!(short["tools"][0]["signature"], signature);
        assert!(short["tools"][0]["about"].as_str().unwrap().len() < 410);
        assert_eq!(short["tools"][1]["signature"], "crm__get(): unknown");
        let full = ask(Some(Detail::Full));
        assert_eq!(full["tools"][0]["result"], output);
        assert_eq!(full["tools"][0]["arguments"]["type"], "object");
        assert!(full["tools"][0]["about"].as_str().unwrap().len() > 410);
        assert_eq!(ask(Some(Detail::Names))["names"], json!([name, "crm__get"]));
        let both = r#"{"query":"list","names":["crm__get"]}"#;
        assert!(describe(&found, &serde_json::from_str(both).unwrap()).is_err());
        let cursor = r#"{"query":"list","cursor":"soon"}"#;
        assert!(describe(&found, &serde_json::from_str(cursor).unwrap()).is_err());
    }

    #[test]
    fn three_hundred_tools_come_in_pages_the_model_can_see() {
        let about = "Reads one of many things. ".repeat(400);
        let names: Vec<_> = (0..300).map(|n| format!("read_thing_{n}")).collect();
        let all: Vec<_> = names.iter().map(|n| (n.as_str(), about.as_str())).collect();
        let found = [(server("many", ""), tools("many", &all))];
        for (query, detail) in [
            ("read", None),
            ("read", Some(Detail::Full)),
            ("", None),
            ("zebra", None),
        ] {
            let mut seen = BTreeSet::new();
            let mut cursor = None;
            loop {
                let asked = Query {
                    cursor,
                    detail,
                    ..search(query)
                };
                let page = describe(&found, &asked).unwrap();
                assert!(page.to_string().len() < psys_types::output::VIEW);
                let tools = page["tools"].as_array().or(page["names"].as_array());
                for tool in tools.unwrap() {
                    let name = tool["name"].as_str().or(tool.as_str()).unwrap();
                    assert!(seen.insert(name.to_owned()), "{name}");
                }
                match page["next"].as_str() {
                    Some(next) => cursor = Some(next.to_owned()),
                    None => break,
                }
            }
            assert_eq!(seen.len(), 300, "{query}");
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
