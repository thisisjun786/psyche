// SPDX-License-Identifier: AGPL-3.0-only
//! A tool with which the model looks up how the product works, in the manual of
//! the version that is running. The product fills a [`Manual`] with texts that its
//! program already carries, such as the help of its commands, so that no second
//! copy can go stale.
use psys_session_journal::tools::Tools;
use psys_types::{ActResult, Json, Opening, Tool};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write, sync::Arc};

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
                "Look up how {product}, the program you run in, works, in its own manual. \
                 Use it when the person asks how to use, set up or fix {product}, or before \
                 you state its commands, settings or limits. Not for their code, other tools \
                 or general questions. Start with search."
            ),
            schema: Json(
                json!({"type":"object","additionalProperties":false,"properties":{
                    "search":{"type":"string","description":"English keywords. Returns the parts that match."},
                    "topic":{"type":"string","description":"One whole topic. Neither lists them."}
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

    /// The parts of all topics that say most about these words, each under the
    /// name of its topic. A word that few parts have counts for more.
    #[must_use]
    pub fn search(&self, words: &str) -> String {
        let wanted: BTreeSet<String> = terms(words).collect();
        let parts: Vec<_> = self
            .topics
            .iter()
            .flat_map(|topic| {
                let mut heading = "";
                parts(&topic.text).into_iter().map(move |part| {
                    if part.starts_with('#') {
                        heading = part.lines().next().unwrap_or_default();
                    }
                    let named = format!("{} {} {heading}", topic.name, topic.about);
                    let named: Vec<_> = terms(&named).collect();
                    (topic.name, part, named, terms(part).collect::<Vec<_>>())
                })
            })
            .collect();
        let mut scores = vec![0.0; parts.len()];
        for word in &wanted {
            let has = |found: &[String]| found.iter().any(|other| alike(word, other));
            let hits: Vec<_> = parts
                .iter()
                .map(|(_, _, named, said)| (has(named), has(said)))
                .collect();
            let count = hits.iter().filter(|(named, said)| *named || *said).count();
            let worth = (1.0 + parts.len() as f64 / count.max(1) as f64).ln();
            for (score, (named, said)) in scores.iter_mut().zip(hits) {
                *score += worth * (f64::from(u8::from(said)) + 0.5 * f64::from(u8::from(named)));
            }
        }
        let mut order: Vec<_> = (0..parts.len()).filter(|&at| scores[at] > 0.0).collect();
        order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
        let best = order.first().map_or(0.0, |&at| scores[at]);
        let mut left = FOUND_BYTES;
        order.retain(|&at| {
            let size = parts[at].1.len() + parts[at].0.len() + 5;
            let fits = scores[at] * 2.0 >= best && size <= left;
            left -= if fits { size } else { 0 };
            fits
        });
        // The topic with the best part goes first, and its parts keep their order.
        let ranked: Vec<_> = order.iter().map(|&at| parts[at].0).collect();
        order.sort_by_key(|&at| (ranked.iter().position(|name| *name == parts[at].0), at));
        let mut page = format!("{} {}, manual, search\n", self.product, self.version);
        if !self.beyond.is_empty() {
            page.push_str(self.beyond);
            page.push('\n');
        }
        if order.is_empty() {
            let names: Vec<_> = self.topics.iter().map(|topic| topic.name).collect();
            let _ = writeln!(
                page,
                "\nNothing matches. Try other English words or a topic: {}",
                names.join(", ")
            );
            return page;
        }
        let mut last = "";
        for at in order {
            let (topic, part, ..) = &parts[at];
            if *topic != last {
                let _ = write!(page, "\n[{topic}]");
                last = topic;
            }
            let _ = writeln!(page, "\n{part}");
        }
        page
    }

    fn answer(&self, args: &str) -> ActResult {
        let Ok(Value::Object(args)) = serde_json::from_str::<Value>(args) else {
            return ActResult::Failed("Expected a JSON object.".into());
        };
        let text = |name: &str| match args.get(name) {
            None | Some(Value::Null) => Ok(""),
            Some(Value::String(text)) => Ok(text.trim()),
            Some(_) => Err(ActResult::Failed(format!("{name} has to be a string."))),
        };
        let (search, topic) = match (text("search"), text("topic")) {
            (Ok(search), Ok(topic)) => (search, topic),
            (Err(wrong), _) | (_, Err(wrong)) => return wrong,
        };
        // A named topic is the narrower wish.
        if topic.is_empty() && !search.is_empty() {
            return ActResult::Completed(self.search(search));
        }
        match self.page(Some(topic)) {
            Ok(page) => ActResult::Completed(page),
            Err(why) => ActResult::Failed(why),
        }
    }
}

/// The most text of one search.
const FOUND_BYTES: usize = 4 * 1024;
/// A longer paragraph, such as a table or a list of commands, is searched by entry.
const PART_BYTES: usize = 600;

/// The words of a text that a search compares, without endings and grammar.
fn terms(text: &str) -> impl Iterator<Item = String> {
    const GRAMMAR: &[&str] = &[
        "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "does", "for", "from", "how",
        "i", "if", "in", "is", "it", "its", "me", "my", "no", "not", "of", "on", "or", "psyche",
        "that", "the", "them", "there", "this", "to", "use", "using", "what", "when", "where",
        "which", "with", "without", "you", "your",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !GRAMMAR.contains(&word.as_str()))
        .map(|word| {
            let ending = ["ing", "ies", "es", "ed", "s", "e", "y"]
                .into_iter()
                .find_map(|end| word.strip_suffix(end).filter(|stem| stem.len() > 2));
            ending.map_or(word.clone(), str::to_owned)
        })
}

/// Equal, or one goes on where the other ends, such as `config` and `configur`.
fn alike(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let rest = long.strip_prefix(short);
    a == b
        || short.chars().count() > 3
            && rest.is_some_and(|rest| rest.chars().all(char::is_alphabetic))
}

/// Whether the line is a row of a table or begins an item of a list.
fn marked(line: &str) -> bool {
    let number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    line.starts_with(['|'])
        || line.starts_with("- ")
        || line.starts_with("* ")
        || number.len() < line.len() && number.starts_with(". ")
}

/// What a search can return: paragraphs, code blocks and the entries of long lists.
/// A line that is indented deeper than the one before belongs to its entry.
fn parts(text: &str) -> Vec<&str> {
    let (mut all, mut from, mut at, mut code) = (Vec::new(), 0, 0, false);
    let mut push = |part: &'_ str, start: usize| {
        if !part.trim().is_empty() {
            all.push((start, start + part.trim_end().len()));
        }
    };
    for line in text.split_inclusive('\n') {
        code ^= line.trim_start().starts_with("```");
        if line.trim().is_empty() && !code {
            push(&text[from..at], from);
            from = at + line.len();
        }
        at += line.len();
    }
    push(&text[from..], from);
    let mut found = Vec::new();
    for (start, end) in all {
        let whole = &text[start..end];
        let depth = |line: &str| line.len() - line.trim_start().len();
        if whole.len() <= PART_BYTES || whole.starts_with("```") {
            found.push(whole);
            continue;
        }
        // The indent that an entry begins with, or `None` after a mark such as "- ",
        // whose further lines are indented as well.
        let (mut from, mut at, mut first) = (0, 0, Some(0));
        for line in whole.split_inclusive('\n') {
            let marked = marked(line.trim_start());
            let indented =
                depth(line) > 0 && first.is_some_and(|first| first == 0 || depth(line) <= first);
            if at > from && (marked || indented) {
                found.push(whole[from..at].trim_end());
                from = at;
            }
            if at == from {
                first = (!marked).then(|| depth(line));
            }
            at += line.len();
        }
        found.push(whole[from..].trim_end());
    }
    found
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
    fn a_search_returns_only_the_entries_that_match() {
        let list = (0..40).fold(String::from("Commands:\n"), |list, n| {
            list + &format!(
                "  harbor berth{n} [NAME]   Show berth {n}\n                 and its ships\n"
            )
        });
        let manual = manual().with("berths", "where ships lie", list).with(
            "ropes",
            "ropes",
            "## Ropes\nTie a bowline.\n\nWet ropes slip.".into(),
        );
        let found = manual.search("How do I configure berth17?");
        assert!(
            found.contains("[berths]\n  harbor berth17 [NAME]"),
            "{found}"
        );
        assert!(found.contains("and its ships") && !found.contains("berth18"));
        assert!(found.contains("Call berths for who is in."));
        let ActResult::Completed(found) = manual.answer(r#"{"search":"bowlines"}"#) else {
            panic!();
        };
        assert!(found.contains("[ropes]\n## Ropes\nTie a bowline.") && !found.contains("Lamps"));
        assert!(manual.search("the").contains("Nothing matches"));
        assert!(manual.search("ships").len() < FOUND_BYTES + 200);
        // A named topic wins, and a wrong kind is refused.
        let both = manual.answer(r#"{"topic":"lamps","search":"ropes"}"#);
        assert!(matches!(both, ActResult::Completed(text) if text.contains("Lamps burn")));
        assert!(matches!(
            manual.answer(r#"{"search":3}"#),
            ActResult::Failed(_)
        ));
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
