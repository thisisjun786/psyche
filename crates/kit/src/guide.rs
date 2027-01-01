// SPDX-License-Identifier: AGPL-3.0-only
//! A tool with which the model looks up how the product works, in the manual of
//! the version that is running. The product fills a [`Manual`] with texts that its
//! program already carries, such as the help of its commands, so that no second
//! copy can go stale.
use psys_session_journal::tools::Tools;
use psys_types::{ActResult, Json, Opening, Tool};
use serde_json::{Value, json};
use std::{fmt::Write, sync::Arc};

pub const GUIDE: &str = "product_guide";

/// The largest answer that a product should give for one topic. Split a longer one.
pub const TOPIC_BYTES: usize = 8 * 1024;

pub struct Topic {
    /// What the model and the person type, such as `fleet` or `fleet/setup`.
    pub name: &'static str,
    /// Its line in the table of contents.
    pub about: &'static str,
    pub text: String,
}

/// The manual of one product in one version.
pub struct Manual {
    pub product: &'static str,
    pub version: &'static str,
    /// Where to look for what a manual cannot know, such as the current state. It
    /// stands below the first line of every answer and may be empty.
    pub beyond: &'static str,
    pub topics: Vec<Topic>,
}

impl Manual {
    #[must_use]
    pub fn new(product: &'static str, version: &'static str) -> Self {
        Self {
            product,
            version,
            beyond: "",
            topics: Vec::new(),
        }
    }

    #[must_use]
    pub fn with(mut self, name: &'static str, about: &'static str, text: String) -> Self {
        self.topics.push(Topic { name, about, text });
        self
    }

    /// The same bytes whatever the topics are, so a new version keeps the
    /// provider's cache of an older conversation.
    #[must_use]
    pub fn tool(&self) -> Tool {
        let product = self.product;
        Tool {
            name: GUIDE.into(),
            about: format!(
                "Look up how {product}, the program you run in, works, in the manual of the \
                 running version. Use it when the person asks how to use, set up or fix \
                 {product}, or before you state one of its commands, settings or limits. Not \
                 for their own code, other tools or general questions."
            ),
            schema: Json(
                json!({"type":"object","additionalProperties":false,"properties":{
                    "topic":{"type":"string","description":"Leave it out to list the topics."}
                }})
                .to_string(),
            ),
        }
    }

    /// One topic, or the table of contents without a name.
    ///
    /// # Errors
    /// Names the topics if there is no such one.
    pub fn page(&self, topic: Option<&str>) -> Result<String, String> {
        let wanted = topic.unwrap_or_default().trim().to_lowercase();
        let mut page = format!("{} {}", self.product, self.version);
        if wanted.is_empty() {
            page.push_str(", manual\n");
        } else {
            let _ = writeln!(page, ", manual: {wanted}");
        }
        if !self.beyond.is_empty() {
            page.push_str(self.beyond);
            page.push('\n');
        }
        page.push('\n');
        if wanted.is_empty() {
            page.push_str("Topics:\n");
            for topic in &self.topics {
                let _ = writeln!(page, "- {}: {}", topic.name, topic.about);
            }
            return Ok(page);
        }
        match self.topics.iter().find(|topic| topic.name == wanted) {
            Some(topic) => Ok(page + topic.text.trim_end() + "\n"),
            None => {
                let names: Vec<_> = self.topics.iter().map(|topic| topic.name).collect();
                Err(format!("There is no such topic. Use {}.", names.join(", ")))
            }
        }
    }

    fn answer(&self, args: &str) -> ActResult {
        let topic = match serde_json::from_str::<Value>(args) {
            Ok(Value::Object(args)) => match args.get("topic") {
                None | Some(Value::Null) => None,
                Some(Value::String(topic)) => Some(topic.clone()),
                Some(_) => return ActResult::Failed("topic has to be a string.".into()),
            },
            _ => return ActResult::Failed("Expected a JSON object.".into()),
        };
        match self.page(topic.as_deref()) {
            Ok(page) => ActResult::Completed(page),
            Err(why) => ActResult::Failed(why),
        }
    }
}

/// Give a new session the tool. A saved one keeps the tools it opened with.
pub fn offer(opening: &mut Opening, manual: &Manual) {
    opening.tools.push(manual.tool());
    opening.grant.tools.push(GUIDE.into());
}

/// Serve [`GUIDE`] beside the session's other tools. It is a read.
#[must_use]
pub fn wrap(tools: Arc<dyn Tools>, manual: Arc<Manual>) -> Arc<dyn Tools> {
    crate::actions::answered(tools, GUIDE, move |call| manual.answer(&call.args))
}

/// The part of a Markdown document under the heading `title`, up to the next
/// heading of any level. A link to another file or heading leads nowhere from an
/// answer, so only its words stay.
///
/// # Errors
/// Fails unless exactly one heading has this title.
pub fn section(document: &str, title: &str) -> Result<String, String> {
    let (mut found, mut inside, mut code) = (0, false, false);
    let (mut text, mut prose) = (String::new(), String::new());
    for line in document.split_inclusive('\n') {
        let fence = line.trim_start().starts_with("```");
        if !code && !fence {
            let name = line.trim_start_matches('#');
            if name.len() < line.len() && name.starts_with(' ') {
                inside = name.trim() == title;
                found += usize::from(inside);
            }
        }
        if fence {
            code = !code;
        }
        if inside && (code || fence) {
            text.push_str(&unlinked(&std::mem::take(&mut prose)));
            text.push_str(line);
        } else if inside {
            prose.push_str(line);
        }
    }
    text.push_str(&unlinked(&prose));
    match found {
        1 => Ok(text.trim_end().to_owned()),
        _ => Err(format!("expected one heading {title:?}, found {found}")),
    }
}

/// `[words](place)` without a web address becomes `words`.
fn unlinked(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("](") {
        out.push_str(before);
        let Some((place, next)) = after.split_once(')') else {
            return out + "](" + after;
        };
        match out.rfind('[') {
            Some(open) if !place.starts_with("http") => {
                out.remove(open);
            }
            _ => {
                let _ = write!(out, "]({place})");
            }
        }
        rest = next;
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual() -> Manual {
        let mut manual = Manual::new("Harbor", "1.2.3");
        manual.beyond = "Call berths for who is in.";
        manual.with("lamps", "the lamps", "Lamps burn oil.\n\n".into())
    }

    #[test]
    fn an_answer_starts_with_the_product_and_its_version() {
        let done = |args| match manual().answer(args) {
            ActResult::Completed(text) => text,
            other => panic!("{other:?}"),
        };
        let list =
            "Harbor 1.2.3, manual\nCall berths for who is in.\n\nTopics:\n- lamps: the lamps\n";
        for args in ["{}", r#"{"topic":null}"#, r#"{"topic":" "}"#] {
            assert_eq!(done(args), list);
        }
        assert_eq!(
            done(r#"{"topic":" Lamps "}"#),
            "Harbor 1.2.3, manual: lamps\nCall berths for who is in.\n\nLamps burn oil.\n"
        );
        for args in ["[]", "{", r#"{"topic":3}"#, r#"{"topic":"ropes"}"#] {
            let ActResult::Failed(why) = manual().answer(args) else {
                panic!("{args}");
            };
            assert!(!args.contains("ropes") || why.contains("lamps"), "{why}");
        }
    }

    #[test]
    fn the_description_names_the_product_and_stays_small() {
        let tool = manual().tool();
        assert!(tool.about.starts_with("Look up how Harbor, "));
        assert!(tool.about.len() + tool.schema.0.len() <= 600);
        assert_eq!(crate::hands::classify(&tool.name), psys_types::Kind::Read);
    }

    #[test]
    fn a_section_ends_at_the_next_heading_and_has_to_be_the_only_one() {
        let text = "# One\nSee [the\nother](#two) and [web](https://a.example).\n\
            ```sh\n# Two\na[1](b)\n```\nEnd.\n\n## Two\nx\n#### Three\ny\n## Three\n";
        assert_eq!(
            section(text, "One").unwrap(),
            "# One\nSee the\nother and [web](https://a.example).\n```sh\n# Two\na[1](b)\n```\nEnd."
        );
        assert_eq!(section(text, "Two").unwrap(), "## Two\nx");
        for title in ["Three", "Four"] {
            assert!(section(text, title).is_err(), "{title}");
        }
    }
}
