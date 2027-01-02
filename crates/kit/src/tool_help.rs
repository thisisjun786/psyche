// SPDX-License-Identifier: AGPL-3.0-only
//! Short definitions for tools that most conversations never use. Every request
//! carries all definitions, so a product names its rare tools and gives each one
//! sentence. The opening then holds their names, arguments and types, and the
//! full words arrive as a result of [`HELP`] once the model wants them.
//!
//! Nothing is switched on later. The opening keeps its bytes from the first
//! request to the last, and with them the provider's cache. A rare tool is
//! called by its own name at any time, with or without a look at its help, so
//! permission, journals and workers see no difference.
use psys_session_journal::tools::Tools;
use psys_types::{ActResult, Json, Opening, Tool};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Gives the full definition of a rare tool. It changes nothing.
pub const HELP: &str = "tool_help";

/// A tool that most conversations never use.
pub struct Rare {
    /// Its full definition.
    pub tool: Tool,
    /// When to use it, and what must not wait for a look at its help.
    pub brief: &'static str,
}

/// Shorten the definitions of `rare` in a new session's opening and add
/// [`HELP`] for them. Call this after every other tool is in place, and never for
/// a saved session, which keeps the definitions it opened with. An opening
/// that has none of them, or gains nothing, stays as it is.
pub fn shorten(opening: &mut Opening, rare: &[Rare]) {
    let mut tools = opening.tools.clone();
    let mut names = Vec::new();
    for tool in &mut tools {
        let Some(one) = rare.iter().find(|one| one.tool.name == tool.name) else {
            continue;
        };
        // A host can have added something for this session, such as the models that
        // a child can have. Only the words that the help gives back may go.
        let Some(own) = tool.about.strip_prefix(one.tool.about.as_str()) else {
            continue;
        };
        let (Ok(current), Ok(full)) = (
            serde_json::from_str(&tool.schema.0),
            serde_json::from_str(&one.tool.schema.0),
        ) else {
            continue;
        };
        tool.about = format!("{}{own}", one.brief);
        tool.schema = Json(bare(&current, &full).to_string());
        names.push(one.tool.name.as_str());
    }
    if names.is_empty() {
        return;
    }
    tools.push(help(&names));
    let size = |tools: &[Tool]| -> usize {
        let one = |tool: &Tool| tool.name.len() + tool.about.len() + tool.schema.0.len();
        tools.iter().map(one).sum()
    };
    if size(&tools) < size(&opening.tools) {
        opening.tools = tools;
        opening.grant.tools.push(HELP.into());
    }
}

fn help(names: &[&str]) -> Tool {
    Tool {
        name: HELP.into(),
        about: "Read the full description of one of these tools, which are only outlined here. \
            Do it before the first call of one, unless its outline already says what you need."
            .into(),
        schema: Json(
            json!({"type":"object","required":["name"],"properties":{
                "name":{"type":"string","enum":names}}})
            .to_string(),
        ),
    }
}

/// The arguments with their names, types and choices. Words and bounds go,
/// because the full definition has them and the tool itself checks them. What
/// only the current definition has, such as an argument added for one session,
/// has no other place and stays whole.
fn bare(current: &Value, full: &Value) -> Value {
    let Value::Object(current) = current else {
        return current.clone();
    };
    let mut kept = Map::new();
    for (key, value) in current {
        let value = match key.as_str() {
            "type" | "enum" | "required" => value.clone(),
            "items" => bare(value, &full["items"]),
            "properties" => {
                let each = value.as_object().into_iter().flatten();
                let each = each.map(|(name, schema)| {
                    let schema = match full["properties"].get(name) {
                        Some(full) => bare(schema, full),
                        None => schema.clone(),
                    };
                    (name.clone(), schema)
                });
                each.collect()
            }
            _ if full.get(key) == Some(value) => continue,
            _ => value.clone(),
        };
        kept.insert(key.clone(), value);
    }
    Value::Object(kept)
}

/// Serve [`HELP`] beside the session's other tools. A saved session can have
/// been opened by another version, and the one that runs is described.
#[must_use]
pub fn wrap(tools: Arc<dyn Tools>, rare: Vec<Rare>) -> Arc<dyn Tools> {
    crate::actions::answered(tools, HELP, move |call| answer(&rare, &call.args))
}

fn answer(rare: &[Rare], args: &str) -> ActResult {
    let asked = serde_json::from_str::<Value>(args).unwrap_or_default();
    let name = asked["name"].as_str().unwrap_or_default();
    match rare.iter().find(|one| one.tool.name == name) {
        Some(Rare { tool, .. }) => ActResult::Completed(format!(
            "{}: {}\nArguments: {}",
            tool.name, tool.about, tool.schema.0
        )),
        None => {
            let names: Vec<_> = rare.iter().map(|one| one.tool.name.as_str()).collect();
            ActResult::Failed(format!(
                "Only these tools have more to read: {}. Any other one is described in full \
                 already.",
                names.join(", ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{ChildGrant, Format, Lane, Limits};

    fn tool(name: &str, about: &str, schema: Value) -> Tool {
        Tool {
            name: name.into(),
            about: about.into(),
            schema: Json(schema.to_string()),
        }
    }

    fn move_boat() -> Tool {
        let words = "Move a boat to another berth. ".repeat(12);
        tool(
            "move_boat",
            &words,
            json!({"type":"object","additionalProperties":false,"required":["boat"],"properties":{
                "boat":{"type":"string","minLength":1,"description":"Its name on the stern."},
                // An argument can have the name of a keyword.
                "description":{"type":"string","description":"For the log."},
                "berths":{"type":"array","maxItems":3,"items":{"type":"object","required":["pier"],
                    "properties":{"pier":{"type":"integer","minimum":1,"description":"Counted from the sea."}}}},
                "speed":{"type":"string","enum":["slow","slower"],"description":"Slow by day."}
            }}),
        )
    }

    fn rare() -> Vec<Rare> {
        vec![Rare {
            tool: move_boat(),
            brief: "Move a boat.",
        }]
    }

    fn opening(tools: Vec<Tool>) -> Opening {
        Opening {
            affinity: crate::fixture::key("help"),
            format: Format::Messages,
            model: "model".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 128,
            lane: Lane("chat".into()),
            fixed: String::new(),
            tail: String::new(),
            shape: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: tools.iter().map(|tool| tool.name.clone()).collect(),
                limits: Limits::OPEN,
            },
            tools,
            parent: None,
        }
    }

    #[test]
    fn a_rare_tool_keeps_its_name_arguments_types_and_choices() {
        let read = tool("read", "Read a file.", json!({"type":"object"}));
        let mut opened = opening(vec![read.clone(), move_boat()]);
        shorten(&mut opened, &rare());
        assert_eq!(opened.tools[0], read);
        assert_eq!(opened.tools[1].name, "move_boat");
        assert_eq!(opened.tools[1].about, "Move a boat.");
        let schema: Value = serde_json::from_str(&opened.tools[1].schema.0).unwrap();
        assert_eq!(
            schema,
            json!({"type":"object","required":["boat"],"properties":{
                "boat":{"type":"string"},
                "description":{"type":"string"},
                "berths":{"type":"array","items":{"type":"object","required":["pier"],
                    "properties":{"pier":{"type":"integer"}}}},
                "speed":{"type":"string","enum":["slow","slower"]}
            }})
        );
        assert_eq!(opened.tools[2].name, HELP);
        assert!(opened.tools[2].schema.0.contains(r#"["move_boat"]"#));
        assert_eq!(opened.grant.tools, ["read", "move_boat", HELP]);
    }

    #[test]
    fn what_only_this_session_has_stays_whole() {
        let mut own = move_boat();
        let mut schema: Value = serde_json::from_str(&own.schema.0).unwrap();
        let crew = json!({"type":"string","description":"One of the crew of today."});
        schema["properties"]["crew"] = crew.clone();
        own.schema = Json(schema.to_string());
        own.about.push_str("\nBoats here: Heron");
        let mut opened = opening(vec![own]);
        shorten(&mut opened, &rare());
        assert_eq!(opened.tools[0].about, "Move a boat.\nBoats here: Heron");
        let schema: Value = serde_json::from_str(&opened.tools[0].schema.0).unwrap();
        assert_eq!(schema["properties"]["crew"], crew);

        // Other words than the help has would be lost.
        let mut other = move_boat();
        other.about = "Row. ".repeat(60);
        let before = opening(vec![other]);
        let mut after = before.clone();
        shorten(&mut after, &rare());
        assert_eq!(after, before);
    }

    #[test]
    fn an_opening_that_gains_nothing_stays_as_it_is() {
        let small = || tool("ring", "Ring.", json!({"type":"object"}));
        let read = tool("read", "Read a file.", json!({"type":"object"}));
        for tools in [vec![], vec![read], vec![small()]] {
            let before = opening(tools);
            let mut after = before.clone();
            let rare = Rare {
                tool: small(),
                brief: "Ring.",
            };
            shorten(&mut after, &[rare]);
            assert_eq!(after, before);
        }
    }

    #[test]
    fn help_gives_back_every_word_and_names_what_it_knows() {
        let full = move_boat();
        let ActResult::Completed(text) = answer(&rare(), r#"{"name":"move_boat"}"#) else {
            panic!("no help")
        };
        assert!(text.contains(&full.about) && text.contains(&full.schema.0));
        for args in [r#"{"name":"read"}"#, "{}", "prose"] {
            let ActResult::Failed(why) = answer(&rare(), args) else {
                panic!("{args}")
            };
            assert!(why.contains("move_boat"));
        }
    }
}
